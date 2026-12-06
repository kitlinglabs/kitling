//! Ordering choices for indexed Resource pages.

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ResourceSort {
    #[default]
    Name,
    LastObservedNewest,
    LastObservedOldest,
    LoadsDescending,
    LoadsAscending,
    AverageTokensDescending,
    AverageTokensAscending,
    ContextImpactDescending,
    CurrentFootprintDescending,
}
