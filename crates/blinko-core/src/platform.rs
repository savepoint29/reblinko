/// Capabilities supplied by a concrete deployment runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlatformCapabilities {
    pub runtime: &'static str,
    pub local_filesystem: bool,
    pub long_lived_process: bool,
    pub background_workers: bool,
    pub scheduler: bool,
    pub stdio_mcp: bool,
}

impl PlatformCapabilities {
    #[must_use]
    pub const fn native() -> Self {
        Self {
            runtime: "native",
            local_filesystem: true,
            long_lived_process: true,
            background_workers: true,
            scheduler: true,
            stdio_mcp: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PlatformCapabilities;

    #[test]
    fn native_runtime_has_long_lived_capabilities() {
        let capabilities = PlatformCapabilities::native();

        assert!(capabilities.local_filesystem);
        assert!(capabilities.background_workers);
        assert!(capabilities.scheduler);
        assert!(capabilities.stdio_mcp);
    }
}
