use std::io::{self, BufWriter, Stdout, Write};
use std::panic::{self, AssertUnwindSafe, PanicHookInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyCode,
    KeyModifiers,
};
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{execute, queue};
use disktop_core::domain::paths::sanitize_text;
use disktop_core::domain::sizes::Units;
use disktop_core::{CancelToken, Error, Result};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGTSTP};
use signal_hook::iterator::Signals;
use signal_hook::low_level::{emulate_default_handler, signal_name};

use crate::background::{self, Rest};
use crate::controller::{Controller, Event};
use crate::services::Services;
use crate::state::AppState;
use crate::theme::Theme;
use crate::views::{ViewContext, draw};

const FRAME: Duration = Duration::from_millis(33);
const SPINNER: Duration = Duration::from_millis(80);
const QUIT_GRACE: Duration = Duration::from_secs(5);
const SIGNAL_GRACE: Duration = Duration::from_secs(3);
const EXIT_CRASHED: i32 = 2;

pub struct TuiOptions {
    pub services: Arc<dyn Services>,
    pub units: Units,
    pub theme: Theme,
    pub threshold: f64,
    pub mouse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Exit(i32),
    Signal(i32),
}

pub fn run_tui(mut options: TuiOptions) -> Result<i32> {
    let services = options.services.clone();
    let view = services.inventory(&CancelToken::new())?;
    let state = AppState::new(view, options.units, services.defaults().stale_after_days);
    let (sender, events) = channel();
    let mut controller = Controller::new(services.clone(), state, sender.clone());

    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP, SIGTSTP]).map_err(broken)?;
    let watching = signals.handle();
    let forward = sender.clone();
    let watcher = thread::spawn(move || {
        for signal in signals.forever() {
            if forward.send(Event::Signal(signal)).is_err() {
                break;
            }
        }
    });

    let hook = PanicHook::install();
    let session = Session::enter(options.mouse).map_err(broken)?;
    let answer = background::ask(options.theme);
    options.theme.painted |= answer.light;
    for key in answer.typed {
        let _ = sender.send(Event::Terminal(key));
    }
    read_input(sender, answer.rest);
    let ending = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut terminal = open_terminal()?;
        controller.start();
        run_loop(&mut terminal, &mut controller, &events, &options, || {
            session.suspend()?;
            open_terminal()
        })
    }));
    drop(session);
    drop(hook);

    if controller.acting() {
        eprintln!("{}", stopping(&ending));
    }
    let grace = match &ending {
        Ok(Ok(Ending::Exit(_))) => QUIT_GRACE,
        _ => SIGNAL_GRACE,
    };
    controller.shutdown(&events, grace, |signal| {
        services.admin().release();
        let _ = emulate_default_handler(signal);
    });
    services.admin().release();
    watching.close();
    let _ = watcher.join();
    match ending {
        Ok(Ok(Ending::Exit(code))) => Ok(code),
        Ok(Ok(Ending::Signal(signal))) => {
            emulate_default_handler(signal).map_err(broken)?;
            Ok(128 + signal)
        }
        Ok(Err(error)) => Err(broken(error)),
        Err(_) => Ok(EXIT_CRASHED),
    }
}

fn stopping(ending: &thread::Result<io::Result<Ending>>) -> String {
    if let Ok(Ok(Ending::Signal(signal))) = ending {
        let name = signal_name(*signal).unwrap_or("a signal");
        format!(
            "Disktop received {name}: stopping after the current item so it is journalled. Send {name} again to stop at once."
        )
    } else {
        "Stopping after the current item so it is journalled. Press Ctrl+C again to stop at once."
            .into()
    }
}

fn broken(error: io::Error) -> Error {
    Error::Internal(format!("The terminal could not be used: {error}"))
}

fn read_input(sender: Sender<Event>, mut rest: Rest) {
    thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if !rest.swallows(&event) && sender.send(Event::Terminal(event)).is_err() {
                return;
            }
        }
        let _ = sender.send(Event::Closed);
    });
}

fn run_loop<B: Backend>(
    terminal: &mut Terminal<B>,
    controller: &mut Controller,
    events: &Receiver<Event>,
    options: &TuiOptions,
    mut suspend: impl FnMut() -> io::Result<Terminal<B>>,
) -> io::Result<Ending> {
    let home = options.services.home().display();
    let mut painted: Option<Instant> = None;
    let mut changed = true;
    loop {
        let since = painted.map_or(Duration::MAX, |at| at.elapsed());
        if changed && since >= FRAME || controller.active() && since >= SPINNER {
            paint(terminal, controller, options, &home)
                .map_err(|error| io::Error::other(error.to_string()))?;
            painted = Some(Instant::now());
            changed = false;
        }
        let since = painted.map_or(Duration::MAX, |at| at.elapsed());
        let received = if changed {
            events.recv_timeout(FRAME.saturating_sub(since))
        } else if controller.active() {
            events.recv_timeout(SPINNER.saturating_sub(since))
        } else {
            events.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let event = match received {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => Event::Closed,
        };
        changed = true;
        match event {
            Event::Task(message) => controller.task(message),
            Event::Terminal(event) if asks_to_suspend(&event) => {
                controller.forget_password();
                *terminal = suspend()?;
            }
            Event::Terminal(event) => controller.terminal(event),
            Event::Signal(SIGTSTP) => {
                controller.forget_password();
                *terminal = suspend()?;
            }
            Event::Signal(signal) => return Ok(Ending::Signal(signal)),
            Event::Closed => return Ok(Ending::Signal(SIGHUP)),
        }
        if let Some(code) = controller.exit() {
            return Ok(Ending::Exit(code));
        }
    }
}

fn asks_to_suspend(event: &crossterm::event::Event) -> bool {
    event
        .as_key_press_event()
        .is_some_and(|key| key.code == KeyCode::Char('z') && key.modifiers == KeyModifiers::CONTROL)
}

fn paint<B: Backend>(
    terminal: &mut Terminal<B>,
    controller: &mut Controller,
    options: &TuiOptions,
    home: &str,
) -> std::result::Result<(), B::Error> {
    let mut drawn = None;
    terminal.draw(|frame| {
        let area = frame.area();
        let context = ViewContext {
            state: &controller.state,
            theme: options.theme,
            now: options.services.now(),
            threshold: options.threshold,
            home,
            offset: 0,
        };
        let screen = draw(frame.buffer_mut(), area, &context, &mut controller.memory);
        drawn = Some((screen, (area.width, area.height)));
    })?;
    if let Some((screen, size)) = drawn {
        controller.drawn(screen, size);
    }
    Ok(())
}

type Screen = CrosstermBackend<BufWriter<Stdout>>;

fn open_terminal() -> io::Result<Terminal<Screen>> {
    Terminal::new(CrosstermBackend::new(BufWriter::with_capacity(
        64 * 1024,
        io::stdout(),
    )))
}

static ENTERED: AtomicBool = AtomicBool::new(false);

struct Session {
    mouse: bool,
}

impl Session {
    fn enter(mouse: bool) -> io::Result<Self> {
        let session = Self { mouse };
        session.take()?;
        Ok(session)
    }

    fn take(&self) -> io::Result<()> {
        ENTERED.store(true, Ordering::SeqCst);
        let entered = enable_raw_mode().and_then(|()| take_screen(&mut io::stdout(), self.mouse));
        if entered.is_err() {
            restore_terminal();
        }
        entered
    }

    fn suspend(&self) -> io::Result<()> {
        restore_terminal();
        emulate_default_handler(SIGTSTP)?;
        self.take()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn restore_terminal() {
    if ENTERED.swap(false, Ordering::SeqCst) {
        let _ = give_screen_back(&mut io::stdout());
        let _ = disable_raw_mode();
    }
}

fn take_screen(out: &mut impl Write, mouse: bool) -> io::Result<()> {
    queue!(
        out,
        EnterAlternateScreen,
        Clear(ClearType::All),
        Hide,
        EnableBracketedPaste
    )?;
    if mouse {
        queue!(out, EnableMouseCapture)?;
    }
    out.flush()
}

fn give_screen_back(out: &mut impl Write) -> io::Result<()> {
    execute!(
        out,
        DisableMouseCapture,
        DisableBracketedPaste,
        Show,
        LeaveAlternateScreen
    )
}

type Hook = Box<dyn Fn(&PanicHookInfo<'_>) + Sync + Send>;

struct PanicHook(Option<Hook>);

impl PanicHook {
    fn install() -> Self {
        let previous = panic::take_hook();
        let screen = thread::current().id();
        panic::set_hook(Box::new(move |panic| {
            if thread::current().id() == screen {
                restore_terminal();
                let message = panic.payload_as_str().unwrap_or("unknown reason");
                eprintln!("Disktop stopped unexpectedly: {}", sanitize_text(message));
            }
        }));
        Self(Some(previous))
    }
}

impl Drop for PanicHook {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            panic::set_hook(previous);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::tests::{changing, fake, panicking};
    use crate::state::Dialog;
    use crate::theme::ColorDepth;
    use crossterm::event::{Event as Input, KeyEvent};
    use ratatui::backend::TestBackend;
    use std::cell::Cell;
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::process::Command;
    use std::ptr;

    fn options() -> TuiOptions {
        TuiOptions {
            services: Arc::new(fake()),
            units: Units::Iec,
            theme: Theme::new(ColorDepth::None, false),
            threshold: 90.0,
            mouse: true,
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Terminal(Input::Key(KeyEvent::new(code, modifiers)))
    }

    fn session(input: Vec<Event>, suspended: &mut usize) -> Ending {
        let options = options();
        let view = options.services.inventory(&CancelToken::new()).unwrap();
        let (sender, events) = channel();
        let state = AppState::new(view, Units::Iec, 183);
        let mut controller = Controller::new(options.services.clone(), state, sender.clone());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        controller.start();
        for event in input {
            sender.send(event).unwrap();
        }
        let ending = run_loop(&mut terminal, &mut controller, &events, &options, || {
            *suspended += 1;
            Ok(Terminal::new(TestBackend::new(80, 24)).unwrap())
        });
        let drawn = terminal.backend().to_string();
        assert!(drawn.contains("Disktop") && drawn.contains("Quit") || *suspended > 0);
        controller.shutdown(&events, QUIT_GRACE, |_| {});
        assert!(!controller.active());
        ending.unwrap()
    }

    #[test]
    fn repeated_sessions_draw_leave_and_finish() {
        for _ in 0..25 {
            let quit = key(KeyCode::Char('q'), KeyModifiers::NONE);
            assert_eq!(session(vec![quit], &mut 0), Ending::Exit(0));
        }
    }

    #[test]
    fn signals_and_a_lost_terminal_end_the_session_and_a_stop_resumes_it() {
        assert_eq!(
            session(vec![Event::Signal(SIGTERM)], &mut 0),
            Ending::Signal(SIGTERM)
        );
        assert_eq!(session(vec![Event::Closed], &mut 0), Ending::Signal(SIGHUP));
        let mut suspended = 0;
        let input = vec![
            Event::Signal(SIGTSTP),
            key(KeyCode::Char('z'), KeyModifiers::CONTROL),
            key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ];
        assert_eq!(session(input, &mut suspended), Ending::Exit(130));
        assert_eq!(suspended, 2);
    }

    #[test]
    fn a_signal_waits_for_a_change_to_journal_and_a_second_one_does_not() {
        let done = CancelToken::new();
        let (mut controller, sender, events) = changing(done.clone());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        sender.send(Event::Signal(SIGTERM)).unwrap();
        let ending = run_loop(
            &mut terminal,
            &mut controller,
            &events,
            &options(),
            || unreachable!(),
        );
        assert_eq!(ending.unwrap(), Ending::Signal(SIGTERM));
        assert!(controller.acting());
        sender.send(Event::Signal(SIGHUP)).unwrap();
        let insisted = Cell::new(0);
        controller.shutdown(&events, Duration::ZERO, |signal| {
            insisted.set(signal);
            done.cancel();
        });
        assert_eq!(insisted.get(), SIGHUP);
        assert!(!controller.acting());
        assert!(matches!(
            controller.state.dialog,
            Some(Dialog::Applied { .. })
        ));
    }

    fn pseudo_terminal() -> (File, File) {
        let size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut ours, mut theirs) = (-1, -1);
        // SAFETY: both descriptors and the size are live, and the null pointers ask for the defaults.
        let opened =
            unsafe { libc::openpty(&mut ours, &mut theirs, ptr::null_mut(), ptr::null(), &size) };
        assert_eq!(opened, 0);
        // SAFETY: openpty has just created both descriptors and nothing else owns them.
        unsafe { (File::from_raw_fd(ours), File::from_raw_fd(theirs)) }
    }

    #[test]
    fn a_panic_gives_the_terminal_back_and_exits_with_2() {
        const CHILD: &str = "DISKTOP_TEST_PANIC";
        if std::env::var_os(CHILD).is_some() {
            let services = Arc::new(panicking());
            std::process::exit(
                run_tui(TuiOptions {
                    services,
                    ..options()
                })
                .unwrap(),
            );
        }
        let (mut ours, theirs) = pseudo_terminal();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--nocapture", "--exact"])
            .arg("app::tests::a_panic_gives_the_terminal_back_and_exits_with_2")
            .env(CHILD, "1")
            .stdin(theirs.try_clone().unwrap())
            .stdout(theirs.try_clone().unwrap())
            .stderr(theirs)
            .spawn()
            .unwrap();
        let (mut shown, mut chunk) = (Vec::new(), [0; 4096]);
        while let Ok(count @ 1..) = ours.read(&mut chunk) {
            shown.extend_from_slice(&chunk[..count]);
        }
        let shown = String::from_utf8_lossy(&shown);
        assert_eq!(child.wait().unwrap().code(), Some(2), "{shown}");
        let entered = shown.find("\u{1b}[?1049h").unwrap();
        let left = shown.find("\u{1b}[?1049l").unwrap();
        let said = shown.find("Disktop stopped unexpectedly: a fixture panics here");
        assert!(entered < left && Some(left) < said, "{shown}");
    }

    #[test]
    fn leaving_a_running_change_says_what_it_waits_for() {
        for (ending, again) in [
            (Ending::Exit(130), "Press Ctrl+C again"),
            (Ending::Signal(SIGTERM), "Send SIGTERM again"),
        ] {
            let text = stopping(&Ok(Ok(ending)));
            assert!(
                text.contains(again) && text.contains("current item"),
                "{text}"
            );
        }
    }

    #[test]
    fn everything_taken_from_the_terminal_is_given_back() {
        let (mut taken, mut returned) = (Vec::new(), Vec::new());
        take_screen(&mut taken, true).unwrap();
        give_screen_back(&mut returned).unwrap();
        let taken = String::from_utf8(taken).unwrap();
        let returned = String::from_utf8(returned).unwrap();
        for mode in ["?1049", "?2004", "?1000", "?1006"] {
            assert!(taken.contains(&format!("{mode}h")), "{mode}");
            assert!(returned.contains(&format!("{mode}l")), "{mode}");
        }
        assert!(taken.contains("?25l") && returned.contains("?25h"));
        let mut plain = Vec::new();
        take_screen(&mut plain, false).unwrap();
        assert!(!String::from_utf8(plain).unwrap().contains("?1000h"));
    }
}
