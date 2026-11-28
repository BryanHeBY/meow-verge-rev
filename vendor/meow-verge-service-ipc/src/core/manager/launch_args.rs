//! The Meow command line used by both start and watchdog restart.

pub(super) fn core_argv(dir: &str, config: &str, controller: &str, named_pipe: bool) -> Vec<String> {
    // Meow's Clap parser treats a single dash followed by a long name
    // as the first short flag, not as a long option.
    let controller_flag = if named_pipe { "--ext-ctl-pipe" } else { "--ext-ctl-unix" };
    ["-d", dir, "-f", config, controller_flag, controller]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::core_argv;

    #[test]
    fn core_arguments_match_meow_cli_on_both_transports() {
        for (named_pipe, option, endpoint) in [
            (false, "--ext-ctl-unix", "/tmp/meow service.sock"),
            (true, "--ext-ctl-pipe", r"\\.\pipe\meow-service"),
        ] {
            assert_eq!(
                core_argv("profile directory", "profile path", endpoint, named_pipe),
                ["-d", "profile directory", "-f", "profile path", option, endpoint],
            );
        }
    }
}
