use disktop_core::domain::paths::sanitize_text;

use crate::completions::{SHELLS, completion_script, is_shell};
use crate::context::CliContext;
use crate::output::EXIT;

pub fn run_completion(context: &CliContext, shell: &str) -> i32 {
    if !is_shell(shell) {
        context.output.stderr(&format!(
            "'completion' generates a script for {}; '{}' is not one of them. Run, for example, 'disktop completion bash'.\n",
            SHELLS.join(", "),
            sanitize_text(shell)
        ));
        return EXIT.operational_error;
    }
    context.output.stdout(&completion_script(shell));
    EXIT.complete
}

#[cfg(test)]
mod tests {
    use crate::commands::testing::Fake;

    #[test]
    fn a_known_shell_gets_its_script_and_another_is_refused() {
        let fake = Fake::new();
        let ran = fake.run(&["completion", "bash"]);
        assert_eq!((ran.status, ran.err.as_str()), (0, ""));
        assert!(ran.out.contains("complete -F _disktop disktop"));

        let ran = fake.run(&["completion", "tcsh\u{1b}[2J"]);
        assert_eq!((ran.status, ran.out.as_str()), (2, ""));
        assert!(ran.err.contains("bash, zsh, fish"));
        assert!(!ran.err.contains('\u{1b}'));
    }
}
