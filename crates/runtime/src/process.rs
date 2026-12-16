//! Child-process primitives re-exported from [`harnesses::process`].

pub use harnesses::process::{
    Bounded, ChildGroup, kill_group, read_all, read_in_background, run_with_deadline,
};
