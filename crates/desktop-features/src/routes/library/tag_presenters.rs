//! Tags in words.
//!
//! A tag is a label across the whole Library; acting on one acts once, on what carries it now.

use crate::routes::library::library_presenters::resource_count_label;
use engine::queries::ResourceTagFilter;

pub(crate) const TAGS: &str = "Tags";
pub(crate) const TAG: &str = "Tag";
pub(crate) const ADD_TAG_PROMPT: &str = "Tag";
pub(crate) const ADD_TAG_LABEL: &str = "Add tag";
pub(crate) const UNTAGGED: &str = "Untagged";
pub(crate) const REMOVE_TAG_FILTER: &str = "Remove tag filter";
pub(crate) const NEW_TAG: &str = "New tag";
pub(crate) const ADD_TAG: &str = "Add";

pub(crate) fn tag_filter_label(filter: &ResourceTagFilter) -> String {
    match filter {
        ResourceTagFilter::Tag(tag) => format!("Tag is {}", visible(tag)),
        ResourceTagFilter::Untagged => UNTAGGED.to_owned(),
    }
}

pub(crate) fn source_filter_label(name: &str) -> String {
    format!("Source is {}", visible(name))
}

pub(crate) const REMOVE_SOURCE_FILTER: &str = "Remove source filter";

pub(crate) fn tag_count_label(name: &str, count: usize) -> String {
    format!("{}, {}", visible(name), resource_count_label(count))
}

pub(crate) fn tag_popover_title(selected: usize) -> String {
    format!("Tag {}", resource_count_label(selected))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TagCheck {
    pub(crate) checked: bool,
    pub(crate) partial: Option<String>,
}

impl TagCheck {
    pub(crate) const fn adds(&self) -> bool {
        !self.checked
    }
}

pub(crate) fn tag_check(carrying: usize, selected: usize) -> TagCheck {
    TagCheck {
        checked: selected > 0 && carrying >= selected,
        partial: (carrying > 0 && carrying < selected).then(|| format!("{carrying} of {selected}")),
    }
}

pub(crate) fn tag_check_label(tag: &str, check: &TagCheck) -> String {
    check.partial.as_ref().map_or_else(
        || visible(tag),
        |partial| format!("{}, {partial}", visible(tag)),
    )
}

pub(crate) fn tag_change_failed(reason: &str) -> String {
    let reason = domain::trust::visible_text(reason.trim().trim_end_matches('.'));
    if reason.is_empty() {
        "Couldn’t change the tags. Try again.".to_owned()
    } else {
        format!("Couldn’t change the tags: {reason}.")
    }
}

fn visible(tag: &str) -> String {
    domain::trust::visible_text(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_filter_and_a_tag_read_as_words() {
        assert_eq!(
            tag_filter_label(&ResourceTagFilter::Tag("review".into())),
            "Tag is review"
        );
        assert_eq!(tag_filter_label(&ResourceTagFilter::Untagged), "Untagged");
        assert_eq!(tag_count_label("review", 4), "review, 4 resources");
        assert_eq!(tag_count_label("review", 1), "review, 1 resource");
    }

    #[test]
    fn a_tag_some_selected_resources_carry_shows_how_many() {
        assert_eq!(tag_popover_title(3), "Tag 3 resources");
        let partial = tag_check(2, 3);
        assert_eq!(
            partial,
            TagCheck {
                checked: false,
                partial: Some("2 of 3".into()),
            }
        );
        assert!(partial.adds(), "a partial tag goes to all of them");
        assert_eq!(tag_check_label("code", &partial), "code, 2 of 3");
        let checked = tag_check(3, 3);
        assert!(checked.checked && checked.partial.is_none() && !checked.adds());
        assert_eq!(tag_check_label("review", &checked), "review");
        assert!(tag_check(0, 3).adds());
    }

    #[test]
    fn a_refused_tag_change_says_why_when_known() {
        assert_eq!(
            tag_change_failed("The Library is busy."),
            "Couldn’t change the tags: The Library is busy."
        );
        assert_eq!(
            tag_change_failed(""),
            "Couldn’t change the tags. Try again."
        );
    }
}
