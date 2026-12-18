//! Core orchestration crate for MediaHub:
//! - O(1) domain router
//! - Plugin registry and request dispatcher
//! - Format selection engine (best video+audio, progressive, audio-only, max-heig
pub mod registry;
pub mod router;
pub mod selector;
pub use registry::{Dispatcher, PluginRegistry};
pub use router::DomainRouter;
pub use selector::{select_formats, FormatPreset, SelectedStream};
