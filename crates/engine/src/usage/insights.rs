//! Resource activity, deletion, ordering, token-footprint, and Usage overview read models.
//!
//! Each named Module owns its domain invariants; consumers import from the owning Module.

#[path = "insights/activity.rs"]
pub mod activity;
#[path = "insights/deletion.rs"]
pub mod deletion;
#[path = "insights/resource_ordering.rs"]
pub mod resource_ordering;
#[path = "insights/token_footprint.rs"]
pub mod token_footprint;
#[path = "insights/usage_overview.rs"]
pub mod usage_overview;
