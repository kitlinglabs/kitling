//! The accessibility tree of a rendered Markdown document.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use gpui::Role;
use markdown::{ParseOptions, mdast::Node};

/// Exposes the Markdown `text` to accessibility clients as one node per block, named by its
/// plain text: markup such as `**`, `|`, backticks, `#` and link addresses is never read out.
///
/// A heading becomes a `Role::Heading` at its level, a paragraph a `Role::Paragraph`, a list
/// item a `Role::ListItem`, each table cell a `Role::Cell`, and a code block a `Role::Code`.
/// Frontmatter is metadata the preview does not show, so it has no node. Text that is not
/// Markdown reads as paragraphs.
///
/// Each node's id comes from its kind, its text and how many blocks of that kind and text came
/// before it, so editing one block keeps the ids of every other block.
///
/// Pass it to `a11y_synthetic_children` on the element that renders the document.
pub fn document_accessibility(builder: &mut gpui::A11ySubtreeBuilder<'_>, text: &str) {
    for block in &*blocks_of(text) {
        let mut node = gpui::accesskit::Node::new(block.role);
        node.set_label(block.label.as_str());
        if let Some(level) = block.level {
            node.set_level(level);
        }
        let id = builder.synthetic_node_id(block.key());
        builder.push_child(id, node);
    }
}

/// One block of a document as assistive technology reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Block {
    role: Role,
    /// A heading's level, 1 to 6.
    level: Option<usize>,
    /// The block's plain text.
    label: String,
    /// How many blocks with this role, level and text came before this one.
    nth: usize,
}

impl Block {
    /// What the block's node id is derived from: unique within the document, and unchanged by
    /// edits to other blocks.
    fn key(&self) -> (Role, Option<usize>, &str, usize) {
        (self.role, self.level, &self.label, self.nth)
    }
}

/// How many documents' blocks are kept, so a document drawn again is not parsed again: the
/// accessibility tree is rebuilt on every frame a client is attached.
const RECENT_DOCUMENTS: usize = 4;

thread_local! {
    static RECENT: RefCell<VecDeque<(String, Rc<[Block]>)>> = RefCell::default();
}

/// The blocks of `text`, parsed once while it stays among the recent documents.
fn blocks_of(text: &str) -> Rc<[Block]> {
    RECENT.with(|recent| {
        let mut recent = recent.borrow_mut();
        if let Some((_, blocks)) = recent.iter().find(|(source, _)| source == text) {
            return Rc::clone(blocks);
        }
        let blocks: Rc<[Block]> = document_blocks(text).into();
        if recent.len() == RECENT_DOCUMENTS {
            recent.pop_back();
        }
        recent.push_front((text.to_owned(), Rc::clone(&blocks)));
        blocks
    })
}

/// The blocks of `text` in reading order, parsed as GitHub-flavoured Markdown with frontmatter.
fn document_blocks(text: &str) -> Vec<Block> {
    let mut options = ParseOptions::gfm();
    options.constructs.frontmatter = true;
    let mut blocks = Blocks::default();
    match markdown::to_mdast(text, &options) {
        Ok(root) => blocks.add(std::slice::from_ref(&root)),
        // Only MDX syntax fails to parse, and it is off; read the lines as they are.
        Err(_) => {
            for line in text.lines() {
                blocks.push(Role::Paragraph, None, plain(line));
            }
        }
    }
    blocks.blocks
}

/// The blocks found so far, and how often each role, level and text has been seen.
#[derive(Default)]
struct Blocks {
    blocks: Vec<Block>,
    seen: HashMap<(Role, Option<usize>, String), usize>,
}

impl Blocks {
    /// Adds the blocks in `nodes` and everything they contain.
    fn add(&mut self, nodes: &[Node]) {
        for node in nodes {
            match node {
                Node::Heading(heading) => self.push(
                    Role::Heading,
                    Some(usize::from(heading.depth)),
                    inline_text(&heading.children),
                ),
                Node::Paragraph(paragraph) => {
                    self.push(Role::Paragraph, None, inline_text(&paragraph.children));
                }
                Node::ListItem(item) => self.add_list_item(&item.children),
                Node::Table(table) => {
                    let cells = table
                        .children
                        .iter()
                        .filter_map(Node::children)
                        .flatten()
                        .filter_map(Node::children);
                    for cell in cells {
                        self.push(Role::Cell, None, inline_text(cell));
                    }
                }
                Node::Code(code) => self.push(Role::Code, None, code.value.trim_end().to_owned()),
                Node::Math(math) => self.push(Role::Code, None, math.value.trim_end().to_owned()),
                // Raw HTML, rules, link definitions and frontmatter are not read as text.
                Node::Html(_)
                | Node::ThematicBreak(_)
                | Node::Definition(_)
                | Node::Yaml(_)
                | Node::Toml(_)
                | Node::MdxjsEsm(_)
                | Node::MdxFlowExpression(_) => {}
                // The document, block quotes, lists and footnotes hold blocks of their own.
                container => {
                    if let Some(children) = container.children() {
                        self.add(children);
                    }
                }
            }
        }
    }

    /// A list item is named by its paragraphs; a list or code block inside it follows it as
    /// blocks of their own.
    fn add_list_item(&mut self, children: &[Node]) {
        let label = children
            .iter()
            .filter_map(|child| match child {
                Node::Paragraph(paragraph) => Some(inline_text(&paragraph.children)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        self.push(Role::ListItem, None, label);
        for child in children {
            if !matches!(child, Node::Paragraph(_)) {
                self.add(std::slice::from_ref(child));
            }
        }
    }

    /// Adds a block, unless it has no text to read.
    fn push(&mut self, role: Role, level: Option<usize>, label: String) {
        if label.is_empty() {
            return;
        }
        let seen = self.seen.entry((role, level, label.clone())).or_default();
        let nth = *seen;
        *seen += 1;
        self.blocks.push(Block {
            role,
            level,
            label,
            nth,
        });
    }
}

/// The text a reader sees in `nodes`: emphasis, code spans and links give their text, images
/// their description; link addresses and raw HTML give nothing. Runs of whitespace, line breaks
/// included, read as one space.
fn inline_text(nodes: &[Node]) -> String {
    let mut text = String::new();
    push_inline_text(nodes, &mut text);
    plain(&text)
}

fn push_inline_text(nodes: &[Node], text: &mut String) {
    for node in nodes {
        match node {
            Node::Text(run) => text.push_str(&run.value),
            Node::InlineCode(code) => text.push_str(&code.value),
            Node::InlineMath(math) => text.push_str(&math.value),
            Node::Image(image) => text.push_str(&image.alt),
            Node::ImageReference(image) => text.push_str(&image.alt),
            Node::Break(_) => text.push(' '),
            Node::Html(_) | Node::FootnoteReference(_) => {}
            parent => {
                if let Some(children) = parent.children() {
                    push_inline_text(children, text);
                }
            }
        }
    }
}

/// `text` with its whitespace collapsed to single spaces and trimmed.
fn plain(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{SharedString, TestAppContext, Window, div, prelude::*};

    fn read(text: &str) -> Vec<(Role, Option<usize>, String)> {
        document_blocks(text)
            .into_iter()
            .map(|block| (block.role, block.level, block.label))
            .collect()
    }

    fn block(role: Role, level: Option<usize>, label: &str) -> (Role, Option<usize>, String) {
        (role, level, label.to_owned())
    }

    /// A table reads cell by cell and an emphasised line as a paragraph, with none of their
    /// markup: no pipes, asterisks, backticks or link addresses.
    #[test]
    fn tables_and_emphasis_read_without_their_markup() {
        let blocks = read(
            "| Name | Kind |\n| --- | --- |\n| **notes** | `skill` |\n\n\
             This is **bold** and *calm*, with [a link](https://example.com).\n",
        );
        assert_eq!(
            blocks,
            [
                block(Role::Cell, None, "Name"),
                block(Role::Cell, None, "Kind"),
                block(Role::Cell, None, "notes"),
                block(Role::Cell, None, "skill"),
                block(Role::Paragraph, None, "This is bold and calm, with a link."),
            ]
        );
        for (_, _, label) in &blocks {
            for markup in ["|", "*", "`", "https://", "["] {
                assert!(!label.contains(markup), "{label:?} contains {markup:?}");
            }
        }
    }

    /// Headings keep their level and read their text without the `#`s.
    #[test]
    fn headings_keep_their_level_and_text() {
        assert_eq!(
            read("# Release notes\n\n## Writing *the* summary\n\nText under it.\n"),
            [
                block(Role::Heading, Some(1), "Release notes"),
                block(Role::Heading, Some(2), "Writing the summary"),
                block(Role::Paragraph, None, "Text under it."),
            ]
        );
    }

    /// Every list item is a node, a nested one after its parent; a code block reads its code.
    #[test]
    fn list_items_and_code_blocks_are_nodes() {
        assert_eq!(
            read("- one\n- **two**\n  - nested\n\n1. first\n\n```sh\nls -la\n```\n"),
            [
                block(Role::ListItem, None, "one"),
                block(Role::ListItem, None, "two"),
                block(Role::ListItem, None, "nested"),
                block(Role::ListItem, None, "first"),
                block(Role::Code, None, "ls -la"),
            ]
        );
    }

    /// Frontmatter is not shown in the preview, so it is not read; plain text reads as
    /// paragraphs.
    #[test]
    fn frontmatter_is_skipped_and_plain_text_is_paragraphs() {
        assert_eq!(
            read("---\nname: notes\n---\n# Notes\n"),
            [block(Role::Heading, Some(1), "Notes")]
        );
        assert_eq!(
            read("First line\nsame paragraph\n\nSecond"),
            [
                block(Role::Paragraph, None, "First line same paragraph"),
                block(Role::Paragraph, None, "Second"),
            ]
        );
    }

    /// Editing one paragraph changes no other block's key; repeated text is told apart by
    /// its occurrence.
    #[test]
    fn keys_survive_edits_to_other_blocks() {
        let before = document_blocks("# Title\n\nFirst.\n\nSame.\n\nSame.\n\n- item\n");
        let after = document_blocks("# Title\n\nFirst, edited.\n\nSame.\n\nSame.\n\n- item\n");
        assert_eq!(before.len(), 5);
        assert_eq!(after.len(), 5);
        assert_eq!(before[0].key(), after[0].key());
        assert_ne!(before[1].key(), after[1].key());
        let later = |blocks: &[Block]| {
            blocks[2..]
                .iter()
                .map(|block| {
                    let (role, level, label, nth) = block.key();
                    (role, level, label.to_owned(), nth)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(later(&before), later(&after));
        assert_eq!(
            later(&before),
            [
                (Role::Paragraph, None, "Same.".to_owned(), 0),
                (Role::Paragraph, None, "Same.".to_owned(), 1),
                (Role::ListItem, None, "item".to_owned(), 0),
            ]
        );
    }

    struct Document {
        text: SharedString,
    }

    impl Render for Document {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let text = self.text.clone();
            div()
                .id("document")
                .role(Role::Document)
                .aria_label("Preview")
                .a11y_synthetic_children(move |builder| document_accessibility(builder, &text))
                .size_full()
        }
    }

    type Synthetic = (String, Role, gpui::accesskit::NodeId);

    /// The document's synthetic nodes as label, role and node id, in label order.
    fn synthetic_nodes(cx: &mut gpui::VisualTestContext) -> Vec<Synthetic> {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window
                .last_a11y_tree()
                .unwrap_or_else(|| panic!("no accessibility tree was built"));
            let mut nodes = tree
                .nodes
                .iter()
                .filter(|(_, node)| {
                    matches!(
                        node.role(),
                        Role::Heading | Role::Paragraph | Role::ListItem | Role::Cell
                    )
                })
                .map(|(id, node)| {
                    (
                        node.label().unwrap_or_default().to_owned(),
                        node.role(),
                        *id,
                    )
                })
                .collect::<Vec<_>>();
            nodes.sort();
            nodes
        })
    }

    /// The document element carries one named node per block, and editing a paragraph keeps
    /// the node ids of the blocks around it.
    #[gpui::test]
    fn the_document_node_holds_its_blocks_with_stable_ids(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Document {
            text: "# Notes\n\nFirst.\n\n| A |\n| - |\n| b |\n".into(),
        });
        cx.update(|window, _| window.force_a11y_active_for_tests(true));
        let before = synthetic_nodes(cx);
        assert_eq!(
            before
                .iter()
                .map(|(label, role, _)| (label.as_str(), *role))
                .collect::<Vec<_>>(),
            [
                ("A", Role::Cell),
                ("First.", Role::Paragraph),
                ("Notes", Role::Heading),
                ("b", Role::Cell),
            ]
        );
        view.update(cx, |document, cx| {
            document.text = "# Notes\n\nFirst, edited.\n\n| A |\n| - |\n| b |\n".into();
            cx.notify();
        });
        let after = synthetic_nodes(cx);
        let id_of = |nodes: &[Synthetic], label: &str| {
            nodes
                .iter()
                .find(|(shown, _, _)| shown == label)
                .map_or_else(|| panic!("no node {label:?}"), |(_, _, id)| *id)
        };
        for label in ["Notes", "A", "b"] {
            assert_eq!(id_of(&before, label), id_of(&after, label), "{label}");
        }
        assert_ne!(id_of(&after, "First, edited."), id_of(&before, "First."));
    }
}
