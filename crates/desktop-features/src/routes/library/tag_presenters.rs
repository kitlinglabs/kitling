//! Tags in words (docs/library-control-plan.md, Phase 3): the details' Tags row, Filters › Tag
//! and its chip, the sidebar's Tags, a tag's page, and the selection's Tag popover. A tag is a
//! label across the whole Library; acting on one acts once, on what carries it now.

use crate::routes::library::library_presenters::resource_count_label;
use crate::routes::usage::usage_presenters::tokens_label;
use engine::queries::ResourceTagFilter;
use engine::read_models::TagSummary;

/// The details' fact label, and the sidebar's group.
pub(crate) const TAGS: &str = "Tags";
/// Filters › Tag, and the selection bar's button.
pub(crate) const TAG: &str = "Tag";
/// The details' Tags row while the Resource has no tag: quiet words that open the tag picker.
pub(crate) const ADD_TAG_PROMPT: &str = "Add tag…";
/// The accessible name of the details' way to the tag picker, and the `+` button's tooltip.
pub(crate) const ADD_TAG_LABEL: &str = "Add tag";
/// Filters › Tag › Untagged: the Resources carrying no tag, for tidying up.
pub(crate) const UNTAGGED: &str = "Untagged";
/// A tag page's More menu.
pub(crate) const RENAME_TAG: &str = "Rename tag";
pub(crate) const REMOVE_TAG: &str = "Remove tag";
/// A tag page's More button.
pub(crate) const TAG_MORE_ACTIONS: &str = "More tag actions";
/// The Rename tag field.
pub(crate) const TAG_NAME: &str = "Tag name";
/// The Tag filter chip's remove button.
pub(crate) const REMOVE_TAG_FILTER: &str = "Remove tag filter";
/// The Tag popover's field and its button.
pub(crate) const NEW_TAG: &str = "New tag";
pub(crate) const ADD_TAG: &str = "Add";
/// The Rename tag dialog's buttons.
pub(crate) const RENAME: &str = "Rename";
pub(crate) const CANCEL: &str = "Cancel";

/// The Tag filter's chip: "Tag is review", or "Untagged".
pub(crate) fn tag_filter_label(filter: &ResourceTagFilter) -> String {
    match filter {
        ResourceTagFilter::Tag(tag) => format!("Tag is {}", visible(tag)),
        ResourceTagFilter::Untagged => UNTAGGED.to_owned(),
    }
}

/// The Source filter's chip: "Source is rust-skills".
pub(crate) fn source_filter_label(name: &str) -> String {
    format!("Source is {}", visible(name))
}

/// The Source filter chip's remove button.
pub(crate) const REMOVE_SOURCE_FILTER: &str = "Remove source filter";

/// A tag chip in the details opens the tag's page.
pub(crate) fn open_tag_label(tag: &str) -> String {
    format!("Open tag {}", visible(tag))
}

/// A tag in the sidebar, for assistive technology: "review, 4 resources".
pub(crate) fn sidebar_tag_label(tag: &TagSummary) -> String {
    format!(
        "{}, {}",
        visible(&tag.name),
        resource_count_label(tag.resource_count)
    )
}

/// How many tags the sidebar lists before "Show N more".
pub(crate) const SIDEBAR_TAGS_SHOWN: usize = 5;

/// The sidebar's Tags group: the tags it lists, most-used first, and the row that shows the
/// rest or folds them away again.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SidebarTags<'a> {
    pub(crate) shown: Vec<&'a TagSummary>,
    /// "Show 7 more" while folded, "Show fewer" once open; nothing when all fit.
    pub(crate) toggle: Option<String>,
}

/// The tags the sidebar lists: by how many Resources carry each, then by name. Folded, the
/// first [`SIDEBAR_TAGS_SHOWN`], and the tag whose page is open (`active`) wherever it falls.
pub(crate) fn sidebar_tags<'a>(
    tags: &'a [TagSummary],
    expanded: bool,
    active: Option<&str>,
) -> SidebarTags<'a> {
    let mut ordered = tags.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        right
            .resource_count
            .cmp(&left.resource_count)
            .then_with(|| left.name.cmp(&right.name))
    });
    if ordered.len() <= SIDEBAR_TAGS_SHOWN {
        return SidebarTags {
            shown: ordered,
            toggle: None,
        };
    }
    if expanded {
        return SidebarTags {
            shown: ordered,
            toggle: Some("Show fewer".to_owned()),
        };
    }
    let total = ordered.len();
    let shown = ordered
        .into_iter()
        .enumerate()
        .filter(|(index, tag)| *index < SIDEBAR_TAGS_SHOWN || Some(tag.name.as_str()) == active)
        .map(|(_, tag)| tag)
        .collect::<Vec<_>>();
    let toggle = Some(format!("Show {} more", total - shown.len()));
    SidebarTags { shown, toggle }
}

/// Under a tag page's name: "4 resources · about 520 tokens at the start of every session",
/// the cost in the harness where its Skills, Agents and Commands that are on cost most. Without
/// a known cost, only the count.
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
    /// "2 of 4 are off", or "Off · costs nothing now" once all are; nothing while none is.
    pub(crate) status: Option<String>,
    /// "Turn off these 4", "Turn off the other 2", or "Turn on these 4".
    pub(crate) action: String,
    /// The action turns them on (every one is off).
    pub(crate) turn_on: bool,
}

/// The tag page's switch; `None` when the tag holds only Instructions.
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

/// "these 4"; "this one" for one.
fn these(count: usize) -> String {
    if count == 1 {
        "this one".to_owned()
    } else {
        format!("these {count}")
    }
}

/// The Tag popover's heading: "Tag 3 resources".
pub(crate) fn tag_popover_title(selected: usize) -> String {
    format!("Tag {}", resource_count_label(selected))
}

/// One tag's checkbox in the Tag popover.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TagCheck {
    /// Every selected Resource carries it.
    pub(crate) checked: bool,
    /// "2 of 3" while some but not all carry it (the box shows a dash).
    pub(crate) partial: Option<String>,
}

impl TagCheck {
    /// Clicking it gives the tag to every selected Resource, unless every one has it already,
    /// when it takes it from them all.
    pub(crate) const fn adds(&self) -> bool {
        !self.checked
    }
}

/// The checkbox of a tag `carrying` of the `selected` Resources carry.
pub(crate) fn tag_check(carrying: usize, selected: usize) -> TagCheck {
    TagCheck {
        checked: selected > 0 && carrying >= selected,
        partial: (carrying > 0 && carrying < selected).then(|| format!("{carrying} of {selected}")),
    }
}

/// The accessible name of a tag's checkbox: "code, 2 of 3", or the tag.
pub(crate) fn tag_check_label(tag: &str, check: &TagCheck) -> String {
    check.partial.as_ref().map_or_else(
        || visible(tag),
        |partial| format!("{}, {partial}", visible(tag)),
    )
}

/// Remove tag asks first: it changes every Resource carrying the tag.
pub(crate) fn remove_tag_prompt(tag: &str, count: usize) -> (String, String) {
    (
        format!("Remove the tag {}?", visible(tag)),
        format!(
            "It comes off the {} that have it. They stay in your Library.",
            resource_count_label(count)
        ),
    )
}

/// A tag change that changed nothing, and why.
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
    fn the_sidebar_lists_the_most_used_tags_then_shows_the_rest_on_request() {
        let named = |name: &str, count: usize| TagSummary {
            name: name.into(),
            ..tag(count, &[], None)
        };
        let shown = |tags: &SidebarTags<'_>| {
            tags.shown
                .iter()
                .map(|tag| tag.name.clone())
                .collect::<Vec<_>>()
        };
        let few = [named("b", 1), named("a", 1)];
        let listed = sidebar_tags(&few, false, None);
        assert_eq!(shown(&listed), ["a", "b"]);
        assert_eq!(listed.toggle, None, "everything fits: nothing to show");

        let many = [
            named("api", 1),
            named("docs", 1),
            named("git", 2),
            named("quality", 2),
            named("release", 1),
            named("review", 2),
            named("writing", 3),
            named("zebra", 1),
        ];
        let folded = sidebar_tags(&many, false, None);
        assert_eq!(
            shown(&folded),
            ["writing", "git", "quality", "review", "api"]
        );
        assert_eq!(folded.toggle.as_deref(), Some("Show 3 more"));
        let open_page = sidebar_tags(&many, false, Some("zebra"));
        assert_eq!(
            shown(&open_page),
            ["writing", "git", "quality", "review", "api", "zebra"],
            "the open tag's page keeps its item"
        );
        assert_eq!(open_page.toggle.as_deref(), Some("Show 2 more"));
        let expanded = sidebar_tags(&many, true, None);
        assert_eq!(expanded.shown.len(), many.len());
        assert_eq!(expanded.toggle.as_deref(), Some("Show fewer"));
    }

    #[test]
    fn a_tag_filter_and_a_tag_read_as_words() {
        assert_eq!(
            tag_filter_label(&ResourceTagFilter::Tag("review".into())),
            "Tag is review"
        );
        assert_eq!(tag_filter_label(&ResourceTagFilter::Untagged), "Untagged");
        assert_eq!(open_tag_label("review"), "Open tag review");
        assert_eq!(sidebar_tag_label(&tag(4, &[], None)), "review, 4 resources");
        assert_eq!(sidebar_tag_label(&tag(1, &[], None)), "review, 1 resource");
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
