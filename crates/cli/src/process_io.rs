use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use disktop_core::CancelToken;
use disktop_core::ports::admin::Secret;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use signal_hook::low_level::emulate_default_handler;

use crate::context::InterruptSource;
use crate::parser::CliOutput;

const STILL_STOPPING: &str = "\nStill stopping: the current item finishes first, so the record of what was done stays exact.\n";

struct Channel {
    writer: Box<dyn Write + Send>,
    open: bool,
    wrote: bool,
    failure: Option<String>,
}

impl Channel {
    fn new(writer: impl Write + Send + 'static) -> Mutex<Self> {
        Mutex::new(Self {
            writer: Box::new(writer),
            open: true,
            wrote: false,
            failure: None,
        })
    }

    fn write(&mut self, message: &str) {
        if !self.open {
            return;
        }
        self.wrote = true;
        let written = self
            .writer
            .write_all(message.as_bytes())
            .and_then(|()| self.writer.flush());
        if let Err(error) = written {
            self.open = false;
            if error.kind() != ErrorKind::BrokenPipe {
                self.failure = Some(error.to_string());
            }
        }
    }
}

pub struct GuardedOutput {
    stdout: Mutex<Channel>,
    stderr: Mutex<Channel>,
}

pub fn guard_streams(
    stdout: impl Write + Send + 'static,
    stderr: impl Write + Send + 'static,
) -> GuardedOutput {
    GuardedOutput {
        stdout: Channel::new(stdout),
        stderr: Channel::new(stderr),
    }
}

impl GuardedOutput {
    pub fn wrote_stdout(&self) -> bool {
        lock(&self.stdout).wrote
    }

    pub fn failure(&self) -> Option<String> {
        lock(&self.stdout).failure.clone()
    }
}

impl CliOutput for GuardedOutput {
    fn stdout(&self, message: &str) {
        lock(&self.stdout).write(message);
    }

    fn stderr(&self, message: &str) {
        lock(&self.stderr).write(message);
    }
}

#[derive(Default)]
struct Listening {
    cancel: Option<CancelToken>,
    received: usize,
}

pub struct SignalInterrupts {
    state: Arc<Mutex<Listening>>,
    output: Arc<dyn CliOutput>,
    before_exit: Arc<dyn Fn() + Send + Sync>,
    installed: OnceLock<()>,
}

pub fn create_interrupt_source(
    output: Arc<dyn CliOutput>,
    before_exit: impl Fn() + Send + Sync + 'static,
) -> SignalInterrupts {
    SignalInterrupts {
        state: Arc::default(),
        output,
        before_exit: Arc::new(before_exit),
        installed: OnceLock::new(),
    }
}

fn deliver(state: &Mutex<Listening>, output: &dyn CliOutput, before_exit: &dyn Fn()) -> bool {
    let mut listening = lock(state);
    let Some(cancel) = listening.cancel.clone() else {
        drop(listening);
        before_exit();
        return false;
    };
    listening.received += 1;
    let received = listening.received;
    drop(listening);
    match received {
        1 => cancel.cancel(),
        2 => output.stderr(STILL_STOPPING),
        _ => {}
    }
    true
}

impl InterruptSource for SignalInterrupts {
    fn listen(&self, cancel: &CancelToken) {
        *lock(&self.state) = Listening {
            cancel: Some(cancel.clone()),
            received: 0,
        };
        self.installed.get_or_init(|| {
            let Ok(mut signals) = Signals::new([SIGINT, SIGTERM, SIGHUP]) else {
                return;
            };
            let state = Arc::clone(&self.state);
            let output = Arc::clone(&self.output);
            let before_exit = Arc::clone(&self.before_exit);
            std::thread::spawn(move || {
                for signal in signals.forever() {
                    if !deliver(&state, &*output, &*before_exit) {
                        let _ = emulate_default_handler(signal);
                    }
                }
            });
        });
    }

    fn stop(&self) {
        *lock(&self.state) = Listening::default();
    }
}

pub struct PasswordPrompt {
    terminal: File,
    before: libc::termios,
}

impl PasswordPrompt {
    pub fn open() -> io::Result<Self> {
        Self::new(File::options().read(true).write(true).open("/dev/tty")?)
    }

    pub fn new(terminal: File) -> io::Result<Self> {
        let mut before = MaybeUninit::uninit();
        // SAFETY: the descriptor is open and before has room for one termios.
        if unsafe { libc::tcgetattr(terminal.as_raw_fd(), before.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: tcgetattr succeeded, so before is initialised.
        let before = unsafe { before.assume_init() };
        let mut silent = before;
        silent.c_lflag &= !(libc::ECHO | libc::ECHONL);
        silent.c_lflag |= libc::ICANON | libc::ISIG;
        silent.c_cc[libc::VSUSP] = 0;
        let prompt = Self { terminal, before };
        prompt.apply(&silent)?;
        Ok(prompt)
    }

    fn apply(&self, settings: &libc::termios) -> io::Result<()> {
        // SAFETY: the descriptor is open and settings is a valid termios.
        if unsafe { libc::tcsetattr(self.terminal.as_raw_fd(), libc::TCSAFLUSH, settings) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn read(&self, prompt: &str, cancel: &CancelToken) -> io::Result<Option<Secret>> {
        (&self.terminal).write_all(prompt.as_bytes())?;
        let typed = read_line(&self.terminal, cancel);
        (&self.terminal).write_all(b"\n")?;
        typed
    }
}

impl Drop for PasswordPrompt {
    fn drop(&mut self) {
        let _ = self.apply(&self.before);
    }
}

fn read_line(mut terminal: &File, cancel: &CancelToken) -> io::Result<Option<Secret>> {
    let mut line = Secret::new();
    let mut pending = [0_u8; 4];
    let mut held = 0;
    loop {
        let mut ready = libc::pollfd {
            fd: terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: ready is one valid pollfd.
        let polled = unsafe { libc::poll(&mut ready, 1, 100) };
        if cancel.is_cancelled() {
            return Ok(None);
        }
        if polled <= 0 {
            continue;
        }
        let read = match terminal.read(&mut pending[held..=held]) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            other => other?,
        };
        if read == 0 || pending[held] == b'\n' {
            return Ok((!line.is_empty()).then_some(line));
        }
        held += 1;
        if let Ok(text) = std::str::from_utf8(&pending[..held]) {
            if !text.chars().all(|character| line.push(character)) {
                return Err(io::Error::other("that password is too long."));
            }
            held = 0;
        } else if held == pending.len() {
            return Err(io::Error::other("that password is not UTF-8 text."));
        }
        if held == 0 {
            // SAFETY: pending is a live local array.
            unsafe { std::ptr::write_volatile(&mut pending, [0; 4]) };
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    #[derive(Clone, Default)]
    struct Stream {
        written: Arc<Mutex<Vec<String>>>,
        fails: Option<i32>,
    }

    impl Stream {
        fn failing(code: i32) -> Self {
            Self {
                fails: Some(code),
                ..Self::default()
            }
        }
    }

    impl Write for Stream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            lock(&self.written).push(String::from_utf8_lossy(buffer).into_owned());
            match self.fails {
                Some(code) => Err(io::Error::from_raw_os_error(code)),
                None => Ok(buffer.len()),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_reader_that_went_away_is_not_an_error_and_gets_nothing_more() {
        let stdout = Stream::failing(libc::EPIPE);
        let stderr = Stream::failing(libc::EPIPE);
        let output = guard_streams(stdout.clone(), stderr.clone());
        output.stdout("first line\n");
        output.stdout("second line\n");
        output.stderr("warning one\n");
        output.stderr("warning two\n");
        assert_eq!(*lock(&stdout.written), ["first line\n"]);
        assert_eq!(*lock(&stderr.written), ["warning one\n"]);
        assert_eq!(output.failure(), None);
        assert!(output.wrote_stdout());
    }

    #[test]
    fn any_other_stdout_failure_is_remembered() {
        let output = guard_streams(Stream::failing(libc::ENOSPC), Stream::default());
        assert!(!output.wrote_stdout());
        output.stdout("{}\n");
        assert!(output.failure().unwrap().contains("No space left"));
    }

    pub(crate) fn pseudo_terminal() -> (File, File) {
        let (mut master, mut terminal) = (0, 0);
        // SAFETY: both out-pointers are valid and the optional arguments are null.
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut terminal,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: openpty returned two descriptors nothing else owns.
        unsafe { (File::from_raw_fd(master), File::from_raw_fd(terminal)) }
    }

    #[test]
    fn a_password_is_read_without_echo() {
        for (typed, expected) in [
            ("pässword\n", Some("pässword")),
            ("\n", None),
            ("typo\u{7f}\u{7f}\u{7f}\u{7f}right\n", Some("right")),
        ] {
            let (mut master, terminal) = pseudo_terminal();
            let reader = std::thread::spawn(move || {
                let prompt = PasswordPrompt::new(terminal.try_clone().unwrap()).unwrap();
                let secret = prompt.read("Password: ", &CancelToken::new());
                (secret.unwrap(), terminal)
            });
            let mut seen = [0_u8; 256];
            let prompted = master.read(&mut seen).unwrap();
            assert_eq!(&seen[..prompted], b"Password: ");
            master.write_all(typed.as_bytes()).unwrap();
            let (secret, terminal) = reader.join().unwrap();
            assert_eq!(
                secret.as_ref().map(Secret::as_bytes),
                expected.map(str::as_bytes)
            );
            let after = master.read(&mut seen).unwrap();
            assert_eq!(&seen[..after], b"\r\n");
            let restored = PasswordPrompt::new(terminal).unwrap().before;
            assert_ne!(restored.c_lflag & libc::ECHO, 0);
        }
    }

    #[test]
    fn a_cancelled_password_prompt_ends_without_a_password() {
        let (_master, terminal) = pseudo_terminal();
        let cancel = CancelToken::new();
        cancel.cancel();
        let prompt = PasswordPrompt::new(terminal).unwrap();
        assert!(prompt.read("Password: ", &cancel).unwrap().is_none());
    }

    #[test]
    fn the_first_interrupt_cancels_the_second_only_says_so() {
        let stderr = Stream::default();
        let output: Arc<dyn CliOutput> = Arc::new(guard_streams(Stream::default(), stderr.clone()));
        let released = Arc::new(Mutex::new(0));
        let releases = Arc::clone(&released);
        let source = create_interrupt_source(Arc::clone(&output), move || *lock(&releases) += 1);
        let deliver = || deliver(&source.state, &*output, &*source.before_exit);
        assert!(!deliver());
        assert_eq!(*lock(&released), 1, "nothing outlives a fatal signal");

        let cancel = CancelToken::new();
        source.listen(&cancel);
        assert!(!cancel.is_cancelled());
        for _ in 0..3 {
            assert!(deliver());
        }
        assert!(cancel.is_cancelled());
        assert_eq!(*lock(&stderr.written), [STILL_STOPPING]);

        assert_eq!(*lock(&released), 1);
        source.stop();
        assert!(!deliver());
        assert_eq!(*lock(&released), 2);
    }
}
