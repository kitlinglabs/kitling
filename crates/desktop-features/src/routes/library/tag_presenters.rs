//! Tags in words: the details' Tags row, Filters › Tag
//! and its chip, the sidebar's Tags, a tag's page, and the selection's Tag popover. A tag is a
//! label across the whole Library; acting on one acts once, on what carries it now.

use crate::routes::library::library_presenters::resource_count_label;
use crate::routes::usage::usage_presenters::tokens_label;
use engine::queries::ResourceTagFilter;
use engine::read_models::TagSummary;

pub(crate) const TAGS: &str = "Tags";
pub(crate) const TAG: &str = "Tag";
pub(crate) const ADD_TAG_PROMPT: &str = "Add tag…";
pub(crate) const ADD_TAG_LABEL: &str = "Add tag";
pub(crate) const UNTAGGED: &str = "Untagged";
pub(crate) const RENAME_TAG: &str = "Rename tag";
pub(crate) const REMOVE_TAG: &str = "Remove tag";
pub(crate) const TAG_MORE_ACTIONS: &str = "More tag actions";
pub(crate) const TAG_NAME: &str = "Tag name";
pub(crate) const REMOVE_TAG_FILTER: &str = "Remove tag filter";
pub(crate) const NEW_TAG: &str = "New tag";
pub(crate) const ADD_TAG: &str = "Add";
pub(crate) const RENAME: &str = "Rename";
pub(crate) use crate::presenters::CANCEL;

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

pub(crate) fn open_tag_label(tag: &str) -> String {
    format!("Open tag {}", visible(tag))
}

pub(crate) fn tag_count_label(name: &str, count: usize) -> String {
    format!("{}, {}", visible(name), resource_count_label(count))
}

pub(crate) fn tag_page_summary(tag: &TagSummary) -> String {
    let count = resource_count_label(tag.resource_count);
    match tag.idle_tokens {
        Some((_, tokens)) if tokens > 0 => format!(
            "{count} · about {} at the start of every session",
            tokens_label(tokens)
        ),
        _ => count,
    }
}

/// What a tag page offers for its Skills, Agents and Commands (Instructions are never off).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TagSwitch {
    pub(crate) status: Option<String>,
    pub(crate) action: String,
    pub(crate) turn_on: bool,
}

pub(crate) fn tag_switch(tag: &TagSummary) -> Option<TagSwitch> {
    let total = tag.switchable.len();
    let off = tag.switchable.iter().filter(|member| member.off).count();
    match (total, off) {
        (0, _) => None,
        (total, 0) => Some(TagSwitch {
            status: None,
            action: format!("Turn off {}", these(total)),
            turn_on: false,
        }),
        (total, off) if off == total => Some(TagSwitch {
            status: Some("Off · costs nothing now".to_owned()),
            action: format!("Turn on {}", these(total)),
            turn_on: true,
        }),
        (total, off) => Some(TagSwitch {
            status: Some(if off == 1 {
                format!("1 of {total} is off")
            } else {
                format!("{off} of {total} are off")
            }),
            action: if total - off == 1 {
                "Turn off the other one".to_owned()
            } else {
                format!("Turn off the other {}", total - off)
            },
            turn_on: false,
        }),
    }
}

fn these(count: usize) -> String {
    if count == 1 {
        "this one".to_owned()
    } else {
        format!("these {count}")
    }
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

pub(crate) fn remove_tag_prompt(tag: &str, count: usize) -> (String, String) {
    (
        format!("Remove the tag {}?", visible(tag)),
        format!(
            "It comes off the {} that have it. They stay in your Library.",
            resource_count_label(count)
        ),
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
    use domain::{harness::HarnessId, identifiers::ResourceId, resource::ResourceKind};
    use engine::read_models::TagMember;

    fn tag(count: usize, off: &[bool], tokens: Option<u64>) -> TagSummary {
        TagSummary {
            name: "review".into(),
            resource_count: count,
            switchable: off
                .iter()
                .enumerate()
                .map(|(index, off)| TagMember {
                    resource_id: ResourceId::try_new(format!("resource-{index}"))
                        .unwrap_or_else(|error| panic!("{error}")),
                    name: format!("Resource {index}"),
                    kind: ResourceKind::Skill,
                    off: *off,
                })
                .collect(),
            idle_tokens: tokens.map(|tokens| (HarnessId::ClaudeCode, tokens)),
        }
    }

    #[test]
    fn a_tag_filter_and_a_tag_read_as_words() {
        assert_eq!(
            tag_filter_label(&ResourceTagFilter::Tag("review".into())),
            "Tag is review"
        );
        assert_eq!(tag_filter_label(&ResourceTagFilter::Untagged), "Untagged");
        assert_eq!(open_tag_label("review"), "Open tag review");
        assert_eq!(tag_count_label("review", 4), "review, 4 resources");
        assert_eq!(tag_count_label("review", 1), "review, 1 resource");
    }

    #[test]
    fn a_tag_page_says_what_its_resources_cost_when_known() {
        assert_eq!(
            tag_page_summary(&tag(4, &[], Some(520))),
            "4 resources · about 520 tokens at the start of every session"
        );
        assert_eq!(tag_page_summary(&tag(4, &[], None)), "4 resources");
        assert_eq!(tag_page_summary(&tag(1, &[], Some(0))), "1 resource");
    }

    #[test]
    fn a_tag_page_turns_off_what_is_on_and_on_once_all_are_off() {
        let switch = |off: &[bool]| tag_switch(&tag(off.len() + 1, off, None));
        assert_eq!(
            switch(&[]),
            None,
            "only an Instruction: nothing to turn off"
        );
        assert_eq!(
            switch(&[false; 4]),
            Some(TagSwitch {
                status: None,
                action: "Turn off these 4".into(),
                turn_on: false,
            })
        );
        assert_eq!(
            switch(&[true, false, true, false]),
            Some(TagSwitch {
                status: Some("2 of 4 are off".into()),
                action: "Turn off the other 2".into(),
                turn_on: false,
            })
        );
        assert_eq!(
            switch(&[true; 4]),
            Some(TagSwitch {
                status: Some("Off · costs nothing now".into()),
                action: "Turn on these 4".into(),
                turn_on: true,
            })
        );
        assert_eq!(
            switch(&[false]).map(|switch| switch.action),
            Some("Turn off this one".into())
        );
        assert_eq!(
            switch(&[true, false]),
            Some(TagSwitch {
                status: Some("1 of 2 is off".into()),
                action: "Turn off the other one".into(),
                turn_on: false,
            })
        );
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
    fn removing_a_tag_says_it_deletes_nothing() {
        assert_eq!(
            remove_tag_prompt("review", 4),
            (
                "Remove the tag review?".to_owned(),
                "It comes off the 4 resources that have it. They stay in your Library.".to_owned()
            )
        );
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
