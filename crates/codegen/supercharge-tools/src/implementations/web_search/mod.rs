pub mod client;
pub(crate) mod router;
mod tool;
mod types;
pub use router::WebSearchRouter;

pub use types::{is_supercharge_api, WebSearchConfig};
