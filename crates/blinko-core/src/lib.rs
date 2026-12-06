#![doc = "Blinko domain, application services, and ports."]

pub mod application;
pub mod context;
pub mod domain;
pub mod error;
pub mod platform;
pub mod ports;

pub use context::{ActorContext, RequestContext};
pub use error::{AppError, AppResult};
pub use platform::PlatformCapabilities;
