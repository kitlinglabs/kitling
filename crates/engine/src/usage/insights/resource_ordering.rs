//! Ordering choices for indexed Resource pages.

/// The field used to order a resource page.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ResourceSort {
    /// Stable case-insensitive name order.
    #[default]
    Name,
    /// Most recently observed resources first.
    LastObservedNewest,
    /// Resources with the oldest observations first.
    LastObservedOldest,
    /// Resources with the most observed loads first.
    LoadsDescending,
    /// Resources with the fewest observed loads first.
    LoadsAscending,
    /// Highest observed average instruction footprint first.
    AverageTokensDescending,
    /// Lowest observed average instruction footprint first.
    AverageTokensAscending,
    /// Highest observed cumulative context impact first.
    ContextImpactDescending,
    /// Highest current rendered instruction footprint first.
    CurrentFootprintDescending,
}
