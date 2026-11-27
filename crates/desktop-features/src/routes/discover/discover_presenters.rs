//! Copy for the Discover page (design spec S7a). Catalog names and summaries are display text
//! from the network: they go through the sanitiser and are never rendered as Markdown. Nothing
//! here calls a pick safe, verified, or official.

use domain::catalog::CatalogEntry;
use domain::harness::HarnessId;
use domain::trust::visible_text;
use domain::upstream::{ProposedSource, UpstreamSourceKind};
use engine::marketplace::NotImported;
use engine::marketplace::{CatalogFlag, CatalogPlugin, PluginSource, plugin_location};
use engine::plugin_provision::InstalledPlugin;
use engine::upstream::UpstreamSourceStatus;
use runtime::discovery::{Bundle, DirectoryEntry, EntryKind, PopularSort};
use runtime::harness_catalog::display_name;
use runtime::sources::Marketplace;

/// Labels the set once, not every card.
pub(crate) const KITLING_PICKS: &str = "Kitling picks";
pub(crate) const INSTALL: &str = "Install";
/// The tooltip of a link to a source's web page.
pub(crate) const OPEN_IN_BROWSER: &str = "Open in browser";

/// A source link's tooltip and accessible name, which say where it goes: the icon does not.
pub(crate) fn source_link_label(address: &str) -> String {
    format!("{OPEN_IN_BROWSER}: {address}")
}

/// Where a link in a skill's instructions goes, from `folder`, the skill's page: a web address as it
/// is, and one relative to the file on that page. Nothing for any other scheme, an anchor, or a way
/// out of the folder, since the text is untrusted and opening a URL can start another app.
pub(crate) fn instructions_link(link: &str, folder: &str) -> Option<String> {
    let lower = link.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(link.to_owned());
    }
    let relative = link.strip_prefix("./").unwrap_or(link);
    let safe = !relative.is_empty()
        && !relative.starts_with(['/', '#', '.'])
        && !relative.contains("..")
        && relative
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./#".contains(ch));
    safe.then(|| format!("{folder}/{relative}"))
}

/// Whether a web page is on GitHub, whose mark its link shows.
pub(crate) fn on_github(page: &str) -> bool {
    page.starts_with("https://github.com/")
}
pub(crate) const ADDED: &str = "Added";
pub(crate) const COULDNT_REFRESH: &str = "Couldn't refresh picks";
/// The picks could not be read at all, so there is nothing to show yet; Retry asks again.
pub(crate) const COULDNT_LOAD: &str = "Couldn't load picks";
/// The ⟳ control's name and tooltip.
pub(crate) const REFRESH_PICKS: &str = "Refresh picks";
pub(crate) const NOTHING_HERE: &str = "Nothing here yet";
pub(crate) const LOADING_PICKS: &str = "Loading picks";
pub(crate) const REFRESHING_PICKS: &str = "Refreshing picks";
/// The section of a skill's detail holding its `SKILL.md`, named as the Library's is.
pub(crate) const INSTRUCTIONS: &str = "Instructions";
pub(crate) const LOADING_INSTRUCTIONS: &str = "Loading instructions";
pub(crate) const COULDNT_LOAD_INSTRUCTIONS: &str = "Couldn't load the instructions";
/// Under instructions cut to the size a detail shows; the source link has them all.
pub(crate) const INSTRUCTIONS_SHORTENED: &str = "Shortened here. The source has the rest.";
pub(crate) const CATEGORIES: &str = "Categories";

pub(crate) const PLUGINS: &str = "Plugins";
/// The marketplace header's button.
pub(crate) const FOLLOW: &str = "Follow";
pub(crate) const UNFOLLOW: &str = "Unfollow";
/// A plugin added to a followed marketplace since the user last saw it.
pub(crate) const NEW: &str = "New";

/// The Follow button's accessible name: "Follow github.com/acme/plugins" or "Unfollow …".
pub(crate) fn follow_label(following: bool, identity: &str) -> String {
    let verb = if following { UNFOLLOW } else { FOLLOW };
    format!("{verb} {}", domain::trust::visible_text(identity))
}

/// A marketplace is shown by its repository, never by the name its catalog gives itself.
pub(crate) fn marketplace_title(marketplace: &Marketplace) -> String {
    visible_text(&marketplace.source.url.short_name())
}

/// The marketplace's full address, under Show details (the heading names its repository).
pub(crate) fn marketplace_address(marketplace: &Marketplace) -> String {
    visible_text(&marketplace.source.kind().identity())
}

/// The name the catalog gives itself, as display text.
pub(crate) fn marketplace_name(marketplace: &Marketplace) -> String {
    visible_text(&marketplace.catalog.name)
}

/// A flag pill (the glossary's "Lookalike") and its reason, the tooltip and accessible
/// description: what a catalog's or plugin's name claims that its repository is not.
pub(crate) fn flag_pill(flag: &CatalogFlag) -> (&'static str, String) {
    let reason = match flag {
        CatalogFlag::Lookalike { known } => format!("Named like {known}"),
        CatalogFlag::ClaimsOfficial => "Its name claims to be official".to_owned(),
        CatalogFlag::LookalikeOwner { known } => lookalike_reason(known),
    };
    (LOOKALIKE, reason)
}

/// The pill of a flagged name.
pub(crate) const LOOKALIKE: &str = "⚑ Lookalike";

/// One pill per label, its reasons joined ("Named like claude-plugins-official. Its name
/// claims to be official"): a name flagged twice shows one "⚑ Lookalike", not two.
pub(crate) fn flag_pills_by_label(flags: &[CatalogFlag]) -> Vec<(&'static str, String)> {
    let mut pills: Vec<(&'static str, String)> = Vec::new();
    for flag in flags {
        let (pill, reason) = flag_pill(flag);
        match pills.iter_mut().find(|(shown, _)| *shown == pill) {
            Some((_, reasons)) => {
                reasons.push_str(". ");
                reasons.push_str(&reason);
            }
            None => pills.push((pill, reason)),
        }
    }
    pills
}

/// "3 plugins couldn't be read": catalog entries left out, for the marketplace's Show
/// details; `None` when every entry was read.
pub(crate) fn unreadable_line(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 plugin couldn't be read".to_owned()),
        count => Some(format!("{count} plugins couldn't be read")),
    }
}

/// "Show 2 more": reveals the next plugins or results (at most [`MAX_CARDS`]).
///
/// [`MAX_CARDS`]: super::discover_picks::MAX_CARDS
pub(crate) fn show_more_label(more: usize) -> String {
    show_more_page_label(more, super::discover_picks::MAX_CARDS)
}

/// "Show 12 more · 34 left" while more remain than one press reveals, else "Show 4 more", when
/// Show more reveals `page` at a time.
pub(crate) fn show_more_page_label(more: usize, page: usize) -> String {
    if more > page {
        format!("Show {page} more · {more} left")
    } else {
        format!("Show {more} more")
    }
}

/// The source a plugin would be installed as (where its catalog says its files are), to tell
/// whether the Library has it; `None` for a plugin Kitling does not fetch.
pub(crate) fn plugin_kind(
    marketplace: &Marketplace,
    plugin: &CatalogPlugin,
) -> Option<UpstreamSourceKind> {
    let location =
        plugin_location(&marketplace.source, &marketplace.commit, &plugin.source).ok()?;
    Some(UpstreamSourceKind::Marketplace {
        catalog: marketplace.source.clone(),
        plugin: plugin.name.clone(),
        location,
        definition: plugin.definition.clone(),
    })
}

/// The plugin's source address, one muted line on its detail, when its files live in another
/// repository than its marketplace's (design S7b note 3); `None` otherwise.
pub(crate) fn plugin_address(marketplace: &Marketplace, plugin: &CatalogPlugin) -> Option<String> {
    match &plugin.source {
        PluginSource::Repository(location)
            if location.url.identity() != marketplace.source.url.identity() =>
        {
            Some(visible_text(&location.kind().identity()))
        }
        _ => None,
    }
}

/// The web page behind a plugin's address: its own repository, else its marketplace's.
pub(crate) fn plugin_page(marketplace: &Marketplace, plugin: &CatalogPlugin) -> String {
    match &plugin.source {
        PluginSource::Repository(location) => location.url.web_page(),
        _ => marketplace.source.url.web_page(),
    }
}

/// Where a directory entry's link goes, to read more: on GitHub a skill's own folder, else the
/// repository's page. Built from the validated address, so it is always `https://`; a path a URL
/// would have to escape falls back to the repository.
pub(crate) fn source_page(source: &ProposedSource) -> String {
    let page = source.url.web_page();
    match &source.path {
        Some(path)
            if source.url.host().eq_ignore_ascii_case("github.com")
                && path
                    .as_str()
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "-_./".contains(ch)) =>
        {
            format!("{page}/tree/HEAD/{}", path.as_str())
        }
        _ => page,
    }
}

/// A plugin's name, safe to show.
pub(crate) fn plugin_name(plugin: &CatalogPlugin) -> String {
    visible_text(&plugin.display_name)
}

/// A plugin's one line, safe to show.
pub(crate) fn plugin_line(plugin: &CatalogPlugin) -> String {
    visible_text(&plugin.description)
}

/// "From an npm package", "From a command": the kind of source a plugin comes from that Kitling
/// does not fetch.
pub(crate) fn from_source(what: &str) -> String {
    let an = what.starts_with("npm") || what.starts_with(['a', 'e', 'i', 'o', 'u']);
    format!("From {} {what}", if an { "an" } else { "a" })
}

/// A plugin that cannot come from this source: the card's line.
pub(crate) const CANT_INSTALL: &str = "Can't be installed";
/// Copies a harness's own install commands; Kitling never runs them.
pub(crate) const COPY_COMMAND: &str = "Copy command";
pub(crate) const COPIED: &str = "Copied";

/// What a plugin gives this user, said on its card only when something is missing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PluginFit {
    /// Everything it declares comes across, as far as is known: no line.
    Full,
    /// Its skills, agents, and commands come; these parts do not ("Skills only · no hooks"),
    /// and why.
    Partial { line: String, reason: String },
    /// Nothing can come across: only `harness`'s own installer takes it.
    Needs {
        harness: HarnessId,
        line: String,
        reason: String,
    },
    /// Its source breaks the source rules.
    Refused { reason: String },
}

impl PluginFit {
    /// The card's line and why, for its tooltip and accessible description.
    pub(crate) fn line(&self) -> Option<(String, String)> {
        match self {
            Self::Full => None,
            Self::Partial { line, reason } | Self::Needs { line, reason, .. } => {
                Some((line.clone(), reason.clone()))
            }
            Self::Refused { reason } => Some((CANT_INSTALL.to_owned(), reason.clone())),
        }
    }
}

/// `parts` in running text, the last joined by `conjunction`: "hooks and MCP servers".
pub(crate) fn parts_in_words(parts: &[NotImported], conjunction: &str) -> String {
    let words: Vec<String> = parts
        .iter()
        .map(|part| {
            let label = part.label();
            if label.starts_with("MCP") {
                label.to_owned()
            } else {
                label.to_lowercase()
            }
        })
        .collect();
    match words.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} {conjunction} {last}", rest.join(", ")),
    }
}

/// What `plugin` of `marketplace` gives this user, from what its catalog entry says, shown on
/// its card before Install. A plugin whose parts are not known yet is [`PluginFit::Full`]:
/// Kitling never guesses. What only its files tell (a member that partly works on its own) is
/// on the installed Resource's page.
pub(crate) fn plugin_fit(marketplace: &Marketplace, plugin: &CatalogPlugin) -> PluginFit {
    match &plugin.source {
        PluginSource::NotImported(what) => PluginFit::Needs {
            harness: marketplace.harness,
            line: format!("Needs {}", display_name(marketplace.harness)),
            reason: from_source(what),
        },
        PluginSource::Refused(reason) => PluginFit::Refused {
            reason: visible_text(reason),
        },
        PluginSource::Folder(_) | PluginSource::Repository(_) if plugin.declares.is_empty() => {
            PluginFit::Full
        }
        PluginSource::Folder(_) | PluginSource::Repository(_) => {
            let parts = parts_in_words(&plugin.declares, "or");
            PluginFit::Partial {
                line: format!("Skills only · no {parts}"),
                reason: format!(
                    "Kitling installs a plugin's skills, agents, and commands, not its {parts}."
                ),
            }
        }
    }
}

/// A plugin's marketplace no longer lists it, or its address can't be read.
pub(crate) const PLUGIN_UNAVAILABLE: &str = "Couldn't find this plugin";

/// A plugin in some of this user's harnesses that Kitling could bring to the rest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginOffer {
    pub(crate) plugin: String,
    pub(crate) repository: String,
    pub(crate) has: Vec<HarnessId>,
    pub(crate) missing: Vec<HarnessId>,
    /// The id each harness that installed it knows it by, for its uninstall once the plugin
    /// moved into Kitling; none for a team plugin, which is the repository's.
    pub(crate) ids: Vec<(HarnessId, String)>,
    /// Claude Code's installed copy, which a move installs from when the plugin's marketplace
    /// no longer lists it; none for a team plugin.
    pub(crate) installed_copy: Option<std::path::PathBuf>,
}

impl PluginOffer {
    /// Names `installed`'s offer, or none when every active harness has it or the Library
    /// already follows it.
    ///
    /// `moving` offers it even when every active harness has it: moving it into Kitling is
    /// worth it on its own.
    fn new(
        installed: &InstalledPlugin,
        active: &[HarnessId],
        sources: &[UpstreamSourceStatus],
        moving: bool,
    ) -> Option<Self> {
        let followed = sources.iter().any(|status| {
            matches!(
                &status.source.kind,
                UpstreamSourceKind::Marketplace { catalog, plugin, .. }
                    if plugin.as_str() == installed.plugin
                        && catalog.url.identity().eq_ignore_ascii_case(&installed.repository)
            )
        });
        let missing: Vec<HarnessId> = active
            .iter()
            .copied()
            .filter(|harness| !installed.harnesses.contains(harness))
            .collect();
        (!followed && (moving || !missing.is_empty())).then(|| Self {
            plugin: installed.plugin.clone(),
            repository: installed.repository.clone(),
            has: installed.harnesses.clone(),
            missing,
            ids: installed.ids.clone(),
            installed_copy: installed.claude_folder.clone(),
        })
    }

    /// Identifies its Install state and controls.
    pub(crate) fn key(&self) -> String {
        format!("offer-{}-{}", self.repository, self.plugin)
    }

    /// The harnesses' full names, for the tooltip.
    pub(crate) fn full(&self) -> String {
        format!("Add to {}", harness_names(&self.missing))
    }
}

/// The harnesses' names in running text, joined by commas and a final "and".
pub(crate) fn harness_names(harnesses: &[HarnessId]) -> String {
    let names: Vec<&str> = harnesses
        .iter()
        .map(|harness| display_name(*harness))
        .collect();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The plugins this user could bring to more of their harnesses.
pub(crate) fn plugin_offers(
    installed: &[InstalledPlugin],
    active: &[HarnessId],
    sources: &[UpstreamSourceStatus],
) -> Vec<PluginOffer> {
    installed
        .iter()
        .filter_map(|plugin| PluginOffer::new(plugin, active, sources, false))
        .collect()
}

/// Every plugin a harness installed that the Library does not follow yet, to move into
/// Kitling.
pub(crate) fn move_offers(
    installed: &[InstalledPlugin],
    active: &[HarnessId],
    sources: &[UpstreamSourceStatus],
) -> Vec<PluginOffer> {
    installed
        .iter()
        .filter_map(|plugin| PluginOffer::new(plugin, active, sources, true))
        .collect()
}

/// The harness's own commands that install `plugin`, to copy; Kitling never runs them. `None`
/// for a marketplace in a folder or on a branch, which these commands cannot name exactly, or
/// any name that is not plainly safe to paste into a shell.
pub(crate) fn install_commands(
    marketplace: &Marketplace,
    plugin: &CatalogPlugin,
) -> Option<String> {
    let source = &marketplace.source;
    if source.path.is_some() || source.reference.is_some() {
        return None;
    }
    let url = source.url.as_str();
    let plain = |text: &str| {
        !text.is_empty()
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/@".contains(&byte))
    };
    let name = plugin.name.as_str();
    if !plain(url) || !plain(name) {
        return None;
    }
    match marketplace.harness {
        HarnessId::ClaudeCode => Some(format!("claude plugin install {name} --marketplace {url}")),
        HarnessId::Codex => {
            let catalog = marketplace.catalog.name.as_str();
            plain(catalog).then(|| {
                format!("codex plugin marketplace add {url}\ncodex plugin add {name}@{catalog}")
            })
        }
        _ => None,
    }
}

/// "Install Release tools", a plugin's Install button's accessible name.
pub(crate) fn install_plugin_label(plugin: &CatalogPlugin) -> String {
    format!("{INSTALL} {}", plugin_name(plugin))
}

/// A pick's name, safe to show.
pub(crate) fn pick_name(entry: &CatalogEntry) -> String {
    visible_text(&entry.name)
}

/// A pick's one line, safe to show.
pub(crate) fn pick_line(entry: &CatalogEntry) -> String {
    visible_text(&entry.summary)
}

/// A pick's provenance, the card's one muted line before Install: "MIT · reviewed 2026-10-30",
/// the licence and the day Kitling reviewed its pinned commit. It never claims the pick is
/// safe; the repository is on its detail.
pub(crate) fn pick_provenance(entry: &CatalogEntry) -> String {
    format!(
        "{} · reviewed {}",
        visible_text(&entry.licence),
        reviewed_day(&entry.reviewed)
    )
}

/// The review day as people read it, "Oct 30, 2026", from the catalog's `2026-10-30`; any other
/// form is shown as written.
fn reviewed_day(reviewed: &str) -> String {
    chrono::NaiveDate::parse_from_str(reviewed, "%Y-%m-%d").map_or_else(
        |_| visible_text(reviewed),
        |day| day.format("%b %-d, %Y").to_string(),
    )
}

/// "Install Release notes", the Install button's accessible name.
pub(crate) fn install_label(entry: &CatalogEntry) -> String {
    format!("{INSTALL} {}", pick_name(entry))
}

// ---------------------------------------------------------------------------------------------
// Search (design spec S7b)
// ---------------------------------------------------------------------------------------------

/// The search field's accessible name; its placeholder is [`SEARCH_PLACEHOLDER`].
pub(crate) const SEARCH_LABEL: &str = "Search";
pub(crate) const SEARCH_PLACEHOLDER: &str = SEARCH_LABEL;
/// The search results' group name.
pub(crate) const RESULTS: &str = "Results";
pub(crate) const NO_MATCHES: &str = "No matches";
/// A marketplace's one action, on its page: the card itself opens that page.
pub(crate) const SHOW_PLUGINS: &str = "Show plugins";

/// "3 results": the count a search announces.
pub(crate) fn results_count(count: usize) -> String {
    match count {
        0 => NO_MATCHES.to_owned(),
        1 => "1 result".to_owned(),
        count => format!("{count} results"),
    }
}

/// Why an owner is flagged, for the pill's tooltip and accessible description.
pub(crate) fn lookalike_reason(known: &str) -> String {
    format!("Owner looks like {}", visible_text(known))
}

/// "Release notes, acme/skills": a result row's accessible name.
pub(crate) fn result_label(name: &str, identity: &str) -> String {
    if identity.is_empty() {
        name.to_owned()
    } else {
        format!("{name}, {identity}")
    }
}

/// "Install release-notes", a result's Install button's accessible name.
pub(crate) fn install_result_label(name: &str) -> String {
    format!("{INSTALL} {name}")
}

/// "Show plugins in acme/plugins", the accessible name of [`SHOW_PLUGINS`].
pub(crate) fn show_plugins_label(name: &str) -> String {
    format!("{SHOW_PLUGINS} in {name}")
}

/// The Popular tab's name.
pub(crate) const POPULAR: &str = "Popular";
/// Names the sorts for `VoiceOver`.
pub(crate) const SORT: &str = "Sort";
/// The sort's tooltip.
pub(crate) const SORT_TIP: &str = "Sort popular skills";
/// The sorts, in the order the menu shows them.
pub(crate) const POPULAR_SORTS: [PopularSort; 4] = [
    PopularSort::MostInstalls,
    PopularSort::MostStars,
    PopularSort::MostActive,
    PopularSort::FromMakers,
];

pub(crate) const fn sort_label(sort: PopularSort) -> &'static str {
    match sort {
        PopularSort::MostInstalls => "Most installs",
        PopularSort::MostStars => "Most stars",
        PopularSort::MostActive => "Most active",
        PopularSort::FromMakers => "From the makers",
    }
}

/// A number short enough for a row: "950", "12.4k", "269k", "1.5M".
fn compact_count(count: u64) -> String {
    /// Tenths of `count / unit`, rounded, without a trailing ".0".
    fn tenths(count: u64, unit: u64, suffix: &str) -> String {
        let tenths = (count * 10 + unit / 2) / unit;
        if tenths.is_multiple_of(10) {
            format!("{}{suffix}", tenths / 10)
        } else {
            format!("{}.{}{suffix}", tenths / 10, tenths % 10)
        }
    }
    match count {
        0..1_000 => count.to_string(),
        1_000..100_000 => tenths(count, 1_000, "k"),
        100_000..999_500 => format!("{}k", (count + 500) / 1_000),
        _ => tenths(count, 1_000_000, "M"),
    }
}

/// A number in full for `VoiceOver` and Show details: "1,511,963".
fn full_count(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// "12 skills", or "1 skill".
fn skills_count(skills: u32) -> String {
    match skills {
        1 => "1 skill".to_owned(),
        _ => format!("{skills} skills"),
    }
}

/// What a directory result's Install says on its detail: "Install 44 skills" for a whole
/// repository, so the size is known before the fetch; else "Install".
pub(crate) fn install_entry_text(entry: &DirectoryEntry) -> String {
    match entry.skills {
        Some(skills) if entry.kind == EntryKind::Repository && skills > 1 => {
            format!("{INSTALL} {}", skills_count(skills))
        }
        _ => INSTALL.to_owned(),
    }
}

/// How often an entry's repository changes, from its active weeks of the last 26. A repository
/// with none says when it last changed.
fn update_frequency(entry: &DirectoryEntry) -> Option<String> {
    match entry.active_weeks {
        13.. => Some("Updated weekly".to_owned()),
        6.. => Some("Updated monthly".to_owned()),
        1.. => Some("Updated occasionally".to_owned()),
        0 => entry
            .updated
            .map(|updated| format!("Updated {}", updated.format("%b %Y"))),
    }
}

/// A Popular row's title. A skill has a name of its own; a marketplace's or repository's would be
/// "skills" or "plugins" over and over, so it goes by owner/repository.
pub(crate) fn popular_title(entry: &DirectoryEntry) -> String {
    match entry.kind {
        EntryKind::Skill => visible_text(&entry.name),
        EntryKind::Marketplace | EntryKind::Repository => visible_text(&entry.identity()),
    }
}

/// What a card's number counts, and so the icon drawn before it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Stat {
    /// skills.sh installs: the download icon.
    Installs,
    /// The installs of a collection's most installed skill: the download icon.
    TopSkill,
    /// GitHub stars: the star icon.
    Stars,
    /// Words that say what they are ("Updated weekly", a pick's licence): no icon.
    Plain,
}

/// A card's number: what it counts, and the short text after its icon ("4.3M").
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CardNumber {
    pub(crate) stat: Stat,
    pub(crate) text: String,
}

impl CardNumber {
    pub(crate) const fn new(stat: Stat, text: String) -> Self {
        Self { stat, text }
    }

    /// Text with no icon.
    pub(crate) const fn plain(text: String) -> Self {
        Self::new(Stat::Plain, text)
    }

    /// The number in words, for a line of prose: "4.3M installs", "38.5k stars".
    pub(crate) fn words(&self) -> String {
        match self.stat {
            Stat::Installs => format!("{} installs", self.text),
            Stat::TopSkill => format!("{} installs of its top skill", self.text),
            Stat::Stars => format!("{} stars", self.text),
            Stat::Plain => self.text.clone(),
        }
    }
}

/// The number `sort` orders by, for this entry: stars where it has no such number.
pub(crate) fn sort_number(entry: &DirectoryEntry, sort: PopularSort) -> CardNumber {
    let stars = || CardNumber::new(Stat::Stars, compact_count(entry.stars.into()));
    match sort {
        PopularSort::MostInstalls => entry.installs.map_or_else(stars, |installs| {
            CardNumber::new(Stat::Installs, compact_count(installs))
        }),
        PopularSort::MostStars | PopularSort::FromMakers => stars(),
        PopularSort::MostActive => update_frequency(entry).map_or_else(stars, CardNumber::plain),
    }
}

/// The installs of a repository's best skill, never a sum: "1.5M top skill" after the icon.
pub(crate) fn top_skill_installs(installs: u64) -> CardNumber {
    CardNumber::new(Stat::TopSkill, compact_count(installs))
}

/// A bundle card's number: its best skill's, never a sum.
pub(crate) fn bundle_number(bundle: &Bundle, sort: PopularSort) -> CardNumber {
    match bundle.best().installs {
        Some(installs) if sort == PopularSort::MostInstalls => top_skill_installs(installs),
        _ => sort_number(bundle.best(), sort),
    }
}

/// A bundle card's line: how many skills the directory lists for it. "37 skills". Its page names
/// them. A bundle always has two or more.
pub(crate) fn bundle_line(bundle: &Bundle) -> String {
    format!("{} skills", bundle.members.len())
}

/// In Install's place on the page of something the Library has.
pub(crate) const OPEN_IN_LIBRARY: &str = "Open in Library";
/// Under Open in Library.
pub(crate) const IN_LIBRARY: &str = "Installed: it's in your Library.";
/// In Install's place on the card of a skill whose name a Skill of the Library has, though no
/// source says it came from there (adopted from an AI tool's folder, or written here).
pub(crate) const IN_YOUR_LIBRARY: &str = "In your Library";
/// Under Open in Library and Install on that skill's page: Install asks before it duplicates.
pub(crate) const NAME_IN_LIBRARY: &str =
    "Your Library has a skill with this name. Install asks whether to keep yours or replace it.";

/// The page's title, in the toolbar, and the first crumb of every page inside it.
pub(crate) const DISCOVER: &str = "Discover";
/// The picks' caption: Kitling reviewed every one.
pub(crate) const REVIEWED_BY_KITLING: &str = "Reviewed by Kitling";
/// Popular's caption, and a search's other results: being listed is not a review.
pub(crate) const NOT_REVIEWED_BY_KITLING: &str = "Not reviewed by Kitling";
/// The subtitle of a repository that lists plugins.
pub(crate) const PLUGIN_COLLECTION: &str = "Plugin collection";
/// A skill's trust note beside its Install.
pub(crate) const READ_BEFORE_INSTALL: &str =
    "Not reviewed by Kitling. Read its instructions before you install it.";
/// A collection's trust note beside Install all.
pub(crate) const CHECK_BEFORE_INSTALL_ALL: &str =
    "Not reviewed by Kitling. Check what each skill does before you install them all.";
/// A plugin collection's trust note.
pub(crate) const CHECK_PLUGINS: &str =
    "Not reviewed by Kitling. Read what a plugin does before you install it.";
/// The hint under "No skills match".
pub(crate) const NO_MATCHES_HINT: &str = "Try fewer or broader words, like the task you want done.";

/// "Collection · 37 skills": what a card or page holding several skills is.
pub(crate) fn collection_line(skills: usize) -> String {
    format!(
        "Collection · {}",
        skills_count(u32::try_from(skills).unwrap_or(u32::MAX))
    )
}

/// What a directory entry is, under its name on a card: who made one skill, or what a
/// repository holding several is.
pub(crate) fn entry_kind_line(entry: &DirectoryEntry) -> String {
    match entry.kind {
        EntryKind::Skill => visible_text(&entry.owner),
        EntryKind::Marketplace => PLUGIN_COLLECTION.to_owned(),
        EntryKind::Repository => entry.skills.map_or_else(
            || "Collection".to_owned(),
            |skills| collection_line(usize::try_from(skills).unwrap_or(usize::MAX)),
        ),
    }
}

/// "Plugin collection · 5 plugins".
pub(crate) fn plugin_collection_line(plugins: usize) -> String {
    match plugins {
        1 => format!("{PLUGIN_COLLECTION} · 1 plugin"),
        count => format!("{PLUGIN_COLLECTION} · {count} plugins"),
    }
}

/// A bundle card's description: the skills it holds by name, "Includes tdd, grill-me, prd and
/// 34 more", most installed first.
pub(crate) fn bundle_preview(bundle: &Bundle) -> String {
    const NAMED: usize = 3;
    let names: Vec<String> = bundle
        .members
        .iter()
        .take(NAMED)
        .map(|member| visible_text(&member.name))
        .collect();
    let more = bundle.members.len().saturating_sub(NAMED);
    match (names.split_last(), more) {
        (None, _) => String::new(),
        (Some((last, [])), 0) => format!("Includes {last}"),
        (Some((last, rest)), 0) => format!("Includes {} and {last}", rest.join(", ")),
        (Some(_), more) => format!("Includes {} and {more} more", names.join(", ")),
    }
}

/// Where Install puts a skill: "Adds it to Claude Code and Codex.".
pub(crate) fn install_target(harnesses: &[HarnessId]) -> String {
    if harnesses.is_empty() {
        "Adds it to your Library.".to_owned()
    } else {
        format!("Adds it to {}.", harness_names(harnesses))
    }
}

/// The search's heading: "7 results for “review”".
pub(crate) fn results_heading(count: usize, query: &str) -> String {
    format!("{} for “{}”", results_count(count), visible_text(query))
}

/// The empty search's title: "No skills match “kubernetes”", naming the kind shown.
pub(crate) fn no_matches_title(noun: &str, query: &str) -> String {
    format!("No {noun} match “{}”", visible_text(query))
}

/// The search's filter by kind, for `VoiceOver`.
pub(crate) const SHOW_KIND: &str = "Show";
/// The empty filtered search's way back to every kind of result.
pub(crate) const SHOW_ALL: &str = "Show all results";

/// The crumb of a search, on a result's page: "Results for “review”".
pub(crate) fn results_crumb(query: &str) -> String {
    format!("Results for “{}”", visible_text(query))
}

/// A crumb's accessible name: "Back to Discover".
pub(crate) fn crumb_label(name: &str) -> String {
    format!("Back to {name}")
}

/// "5 plugins", or "1 plugin": a plugin list's heading.
pub(crate) fn plugins_count(plugins: usize) -> String {
    match plugins {
        1 => "1 plugin".to_owned(),
        count => format!("{count} plugins"),
    }
}

/// "37 skills": a collection's list heading.
pub(crate) fn skills_heading(skills: usize) -> String {
    skills_count(u32::try_from(skills).unwrap_or(u32::MAX))
}

/// "Install all 37": a collection's primary, sized so the count is known before the sheet.
pub(crate) fn install_all_count(skills: usize) -> String {
    format!("{INSTALL_ALL} {skills}")
}

/// What Follow does, under it.
pub(crate) const fn follow_caption(following: bool) -> &'static str {
    if following {
        "Plugins it adds later are marked New."
    } else {
        "Follow to mark plugins it adds later as New."
    }
}

/// The one letter on a card's or page's tile: the first letter or digit of `name`, uppercased.
pub(crate) fn monogram(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// A listed skill's facts, for its page's side panel: who made it and its numbers, each on its
/// own row.
pub(crate) fn detail_facts(entry: &DirectoryEntry) -> Vec<(&'static str, String)> {
    [
        Some(("Author", visible_text(&entry.owner))),
        entry
            .installs
            .map(|installs| ("Installs", compact_count(installs))),
        entry.skills.map(|skills| ("Skills", skills.to_string())),
        Some(("Stars", compact_count(entry.stars.into()))),
        update_frequency(entry).map(|line| ("Activity", line)),
        entry
            .licence
            .as_ref()
            .map(|licence| ("Licence", visible_text(licence))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Instructions without their own leading `# Title`: the page already shows the name above them.
pub(crate) fn without_title(text: &str) -> &str {
    let start = text.len() - text.trim_start().len();
    let rest = &text[start..];
    if !rest.starts_with("# ") {
        return text;
    }
    rest.find('\n')
        .map_or("", |end| rest[end + 1..].trim_start_matches('\n'))
}

/// Empties the search, after "No matches".
pub(crate) const CLEAR_SEARCH: &str = "Clear search";
/// A bundle's primary: everything its repository holds, shown in the sheet.
pub(crate) const INSTALL_ALL: &str = "Install all";

/// The Popular row's spoken name, with its numbers in words and where they came from.
pub(crate) fn popular_label(entry: &DirectoryEntry) -> String {
    [
        Some(popular_title(entry)),
        (entry.kind == EntryKind::Skill).then(|| visible_text(&entry.identity())),
        entry
            .installs
            .map(|installs| format!("{} installs on skills.sh", full_count(installs))),
        entry.skills.map(skills_count),
        Some(format!("{} GitHub stars", full_count(entry.stars.into()))),
        update_frequency(entry).map(|line| line.to_lowercase()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

#[cfg(test)]
mod popular_tests {
    use super::*;
    use crate::routes::discover::discover_search::tests::repository;

    /// A skill links to its own folder; a repository, or a path a URL would have to escape, to the
    /// repository's page.
    #[test]
    fn the_source_link_goes_to_the_skills_own_folder() {
        let mut entry = repository("acme", "skills", "");
        assert_eq!(source_page(&entry.source), "https://github.com/acme/skills");
        entry.source.path = Some(
            domain::upstream::UpstreamPath::parse("skills/.curated/tdd")
                .unwrap_or_else(|_| panic!("a path")),
        );
        assert_eq!(
            source_page(&entry.source),
            "https://github.com/acme/skills/tree/HEAD/skills/.curated/tdd"
        );
        entry.source.path = Some(
            domain::upstream::UpstreamPath::parse("skills/a b?c")
                .unwrap_or_else(|_| panic!("a path")),
        );
        assert_eq!(source_page(&entry.source), "https://github.com/acme/skills");
    }

    /// A bundle's row names what it holds and its best skill's number, never a sum.
    #[test]
    fn a_bundle_says_what_it_holds() {
        let skill = |name: &str, installs: u64| {
            let mut entry = repository("acme", "kit", "");
            entry.kind = EntryKind::Skill;
            entry.name = name.to_owned();
            entry.installs = Some(installs);
            std::sync::Arc::new(entry)
        };
        let mut bundle = Bundle {
            owner: "acme".into(),
            repository: "kit".into(),
            source: repository("acme", "kit", "").source,
            members: vec![skill("big", 1_500_000), skill("small", 90)],
        };
        assert_eq!(bundle_line(&bundle), "2 skills");
        assert_eq!(
            bundle_number(&bundle, PopularSort::MostInstalls),
            CardNumber::new(Stat::TopSkill, "1.5M".to_owned())
        );
        bundle.members.push(skill("tiny", 1));
        bundle.members.push(skill("least", 1));
        assert_eq!(bundle_line(&bundle), "4 skills");
    }

    /// Install says where it puts a skill: the user's own apps.
    #[test]
    fn install_names_the_users_apps() {
        assert_eq!(
            install_target(&[HarnessId::ClaudeCode, HarnessId::Codex]),
            "Adds it to Claude Code and Codex."
        );
        assert_eq!(install_target(&[]), "Adds it to your Library.");
    }

    /// A bundle card names its skills, most installed first, and how many more.
    #[test]
    fn a_bundle_card_names_its_skills() {
        let skill = |name: &str| {
            let mut entry = repository("acme", "kit", "");
            entry.name = name.to_owned();
            std::sync::Arc::new(entry)
        };
        let mut bundle = Bundle {
            owner: "acme".into(),
            repository: "kit".into(),
            source: repository("acme", "kit", "").source,
            members: vec![skill("tdd"), skill("prd")],
        };
        assert_eq!(bundle_preview(&bundle), "Includes tdd and prd");
        bundle.members.push(skill("grill"));
        assert_eq!(bundle_preview(&bundle), "Includes tdd, prd and grill");
        bundle.members.push(skill("plan"));
        bundle.members.push(skill("ship"));
        assert_eq!(
            bundle_preview(&bundle),
            "Includes tdd, prd, grill and 2 more"
        );
    }

    /// The page names a skill above its instructions, so their own title goes.
    #[test]
    fn instructions_lose_their_own_title() {
        assert_eq!(without_title("# Find Skills\n\nUse it.\n"), "Use it.\n");
        assert_eq!(without_title("\n# Find Skills"), "");
        assert_eq!(without_title("## When\nUse it."), "## When\nUse it.");
        assert_eq!(without_title("Use it."), "Use it.");
    }

    /// An install count's icon is the app's own file: the bundled icon set has no download glyph.
    #[test]
    fn the_install_icon_ships_with_the_app() {
        assert!(crate::app_asset_exists(
            desktop_ui::primitives::button::DOWNLOAD_ICON_PATH
        ));
    }

    /// Prose says a number in words: "1.5M installs", "1.2k stars".
    #[test]
    fn a_number_reads_in_words() {
        assert_eq!(
            CardNumber::new(Stat::TopSkill, "1.5M".to_owned()).words(),
            "1.5M installs of its top skill"
        );
        assert_eq!(
            CardNumber::new(Stat::Stars, "1.2k".to_owned()).words(),
            "1.2k stars"
        );
    }

    #[test]
    fn a_tile_shows_the_first_letter() {
        assert_eq!(monogram("find-skills"), "F");
        assert_eq!(monogram("@acme/kit"), "A");
        assert_eq!(monogram("…"), "");
    }

    /// A listed skill's page lists its facts one per row, in short numbers.
    #[test]
    fn a_skill_page_lists_its_facts() {
        let mut entry = repository("acme", "kit", "");
        entry.installs = Some(4_300_000);
        entry.licence = Some("MIT".to_owned());
        assert_eq!(
            detail_facts(&entry),
            vec![
                ("Author", "acme".to_owned()),
                ("Installs", "4.3M".to_owned()),
                ("Stars", "1.2k".to_owned()),
                ("Activity", "Updated weekly".to_owned()),
                ("Licence", "MIT".to_owned()),
            ]
        );
    }

    #[test]
    fn search_copy_quotes_the_words() {
        assert_eq!(results_heading(7, "review"), "7 results for “review”");
        assert_eq!(results_heading(1, "review"), "1 result for “review”");
        assert_eq!(no_matches_title("skills", "helm"), "No skills match “helm”");
        assert_eq!(collection_line(37), "Collection · 37 skills");
        assert_eq!(plugin_collection_line(1), "Plugin collection · 1 plugin");
        assert_eq!(install_all_count(37), "Install all 37");
    }

    /// A whole repository's Install says how much it brings; one skill's says Install.
    #[test]
    fn install_names_a_whole_repositorys_size() {
        let mut entry = repository("openai", "skills", "");
        entry.kind = EntryKind::Repository;
        entry.skills = Some(44);
        assert_eq!(install_entry_text(&entry), "Install 44 skills");
        assert_eq!(popular_title(&entry), "openai/skills");
        entry.skills = Some(1);
        assert_eq!(install_entry_text(&entry), "Install");
        entry.kind = EntryKind::Skill;
        entry.skills = None;
        assert_eq!(install_entry_text(&entry), "Install");
    }

    #[test]
    fn counts_stay_short_on_a_row_and_exact_in_words() {
        assert_eq!(compact_count(950), "950");
        assert_eq!(compact_count(12_400), "12.4k");
        assert_eq!(compact_count(48_000), "48k");
        assert_eq!(compact_count(268_500), "269k");
        assert_eq!(compact_count(999_499), "999k");
        assert_eq!(compact_count(999_500), "1M");
        assert_eq!(compact_count(1_511_963), "1.5M");
        assert_eq!(full_count(950), "950");
        assert_eq!(full_count(1_511_963), "1,511,963");
    }

    #[test]
    fn active_weeks_become_how_often_it_updates() {
        let mut entry = repository("acme", "kit", "");
        for (weeks, line) in [
            (26, "Updated weekly"),
            (13, "Updated weekly"),
            (12, "Updated monthly"),
            (6, "Updated monthly"),
            (5, "Updated occasionally"),
            (1, "Updated occasionally"),
            (0, "Updated Oct 2026"),
        ] {
            entry.active_weeks = weeks;
            assert_eq!(update_frequency(&entry).as_deref(), Some(line));
        }
    }

    /// The row is short; `VoiceOver` hears the numbers in words, and names where they came from.
    /// A row shows only the number its list sorts by; the detail shows them all, and the spoken
    /// name says them in words.
    #[test]
    fn a_row_shows_the_number_it_sorts_by() {
        let mut entry = repository("acme", "kit", "");
        entry.kind = EntryKind::Skill;
        entry.installs = Some(48_000);
        entry.stars = 12_400;
        assert_eq!(popular_title(&entry), "kit");
        assert_eq!(entry_kind_line(&entry), "acme");
        assert_eq!(
            sort_number(&entry, PopularSort::MostInstalls),
            CardNumber::new(Stat::Installs, "48k".to_owned())
        );
        assert_eq!(
            sort_number(&entry, PopularSort::MostStars),
            CardNumber::new(Stat::Stars, "12.4k".to_owned())
        );
        assert_eq!(
            sort_number(&entry, PopularSort::MostActive),
            CardNumber::plain("Updated weekly".to_owned())
        );
        assert_eq!(
            sort_number(&entry, PopularSort::MostInstalls).words(),
            "48k installs"
        );
        assert_eq!(
            popular_label(&entry),
            "kit, acme/kit, 48,000 installs on skills.sh, 12,400 GitHub stars, updated weekly"
        );
    }

    /// Links in instructions open the web or the skill's own files, and nothing else.
    #[test]
    fn instruction_links_only_reach_the_web_and_the_skills_files() {
        let folder = "https://github.com/acme/kit/tree/HEAD/skills/tdd";
        let link = |target| instructions_link(target, folder);
        assert_eq!(
            link("https://example.com/a").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            link("tests.md").as_deref(),
            Some("https://github.com/acme/kit/tree/HEAD/skills/tdd/tests.md")
        );
        assert_eq!(
            link("./refs/a.md#b").as_deref(),
            Some("https://github.com/acme/kit/tree/HEAD/skills/tdd/refs/a.md#b")
        );
        for refused in [
            "file:///etc/passwd",
            "x-apple.systempreferences:com.apple",
            "vscode://run",
            "javascript:alert(1)",
            "../other/SKILL.md",
            "/etc/passwd",
            "#top",
            "",
        ] {
            assert_eq!(link(refused), None, "{refused}");
        }
    }

    /// A whole repository says how many skills it holds, in place of installs.
    #[test]
    fn a_repository_says_how_many_skills_it_holds() {
        let mut entry = repository("acme", "kit", "");
        entry.kind = EntryKind::Repository;
        entry.skills = Some(12);
        assert_eq!(popular_title(&entry), "acme/kit");
        assert_eq!(entry_kind_line(&entry), "Collection · 12 skills");
        assert_eq!(
            sort_number(&entry, PopularSort::MostInstalls),
            CardNumber::new(Stat::Stars, "1.2k".to_owned())
        );
        assert!(detail_facts(&entry).contains(&("Skills", "12".to_owned())));
        entry.skills = Some(1);
        assert!(popular_label(&entry).contains("acme/kit, 1 skill, "));
    }

    /// An entry with no count says nothing about installs, and doesn't credit skills.sh.
    #[test]
    fn no_install_count_is_never_shown_as_zero() {
        let entry = repository("acme", "kit", "");
        assert_eq!(
            sort_number(&entry, PopularSort::MostInstalls).stat,
            Stat::Stars
        );
        assert!(
            detail_facts(&entry)
                .iter()
                .all(|(label, _)| *label != "Installs")
        );
    }
}

#[cfg(test)]
#[path = "discover_presenters_tests.rs"]
mod tests;
