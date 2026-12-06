pub mod direct_upload;
mod local;

pub use local::{DEFAULT_LOCAL_STORAGE_ROOT, LocalStorage};

mod s3;
pub use s3::S3Storage;
mod profiles;
pub use profiles::{
    AddressingStyle, S3Profile, StorageRouter, StorageVendor, configured_storage, default_profile,
    load_profiles, read_storage, save_profile, set_default, vendor_templates,
};

mod live;
pub use live::LiveStorage;
mod diagnostics;
pub use diagnostics::{cleanup_probe, management, probe};
