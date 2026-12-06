#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMode {
    All,
    Server,
    Worker,
    Scheduler,
    Help,
}

impl RuntimeMode {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("all") {
            "all" => Ok(Self::All),
            "server" => Ok(Self::Server),
            "worker" => Ok(Self::Worker),
            "scheduler" => Ok(Self::Scheduler),
            "help" | "--help" | "-h" => Ok(Self::Help),
            other => Err(format!(
                "unknown runtime mode '{other}'; expected all, server, worker, scheduler, or help"
            )),
        }
    }

    #[must_use]
    pub const fn usage() -> &'static str {
        "Usage: blinko-native [all|server|worker|scheduler|help] or blinko-native restore <backup.zip>; \
         blinko-native migrate; blinko-native background-once [--max-jobs N] [--max-seconds N]; \
         blinko-native repair-file-operations [--dry-run]; blinko-native repair-folder-markers [--dry-run]"
    }
}

#[cfg(test)]
mod tests {
    use super::RuntimeMode;

    #[test]
    fn parses_runtime_modes_and_defaults_to_all() {
        assert_eq!(RuntimeMode::parse(None), Ok(RuntimeMode::All));
        assert_eq!(RuntimeMode::parse(Some("all")), Ok(RuntimeMode::All));
        assert_eq!(RuntimeMode::parse(Some("server")), Ok(RuntimeMode::Server));
        assert_eq!(RuntimeMode::parse(Some("worker")), Ok(RuntimeMode::Worker));
        assert_eq!(
            RuntimeMode::parse(Some("scheduler")),
            Ok(RuntimeMode::Scheduler)
        );
        assert_eq!(RuntimeMode::parse(Some("help")), Ok(RuntimeMode::Help));
        assert_eq!(RuntimeMode::parse(Some("--help")), Ok(RuntimeMode::Help));
        assert!(RuntimeMode::parse(Some("unknown")).is_err());
    }
}
