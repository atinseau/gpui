//! The accessibility elements of a window, built from its AccessKit tree, which the iOS backend
//! exposes to VoiceOver as `UIAccessibilityElement`s. This module uses no UIKit, so that its
//! tests run on any platform.

use accesskit::{Action, NodeId, Rect, Role, Toggled};
use accesskit_consumer::{NodeRef, TreeState, common_filter};

/// The traits of an element, which the iOS backend maps to `UIAccessibilityTraits`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ElementTraits {
    pub button: bool,
    pub link: bool,
    pub header: bool,
    pub selected: bool,
    pub not_enabled: bool,
    pub adjustable: bool,
    pub search_field: bool,
    pub static_text: bool,
    pub image: bool,
}

/// An element that VoiceOver reads and activates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AccessibleElement {
    pub node: NodeId,
    pub label: String,
    pub value: Option<String>,
    /// The bounds of the element in points, in the coordinates of the window.
    pub bounds: Rect,
    pub traits: ElementTraits,
    /// What activating the element with a double tap asks for, if anything.
    pub activation: Option<Action>,
}

/// The elements of the tree in reading order. An element with an action, a text input or text
/// of its own is one element, which reads the text of its descendants when it has no label.
/// The controls inside an element, such as the close button of a tab, are elements of their
/// own that follow it. Other nodes only group their descendants.
///
/// GPUI gives AccessKit bounds in pixels, which `scale_factor` converts to the points of UIKit.
pub(crate) fn accessible_elements(tree: &TreeState, scale_factor: f64) -> Vec<AccessibleElement> {
    let mut elements = Vec::new();
    collect_elements(&tree.root(), scale_factor, &mut elements);
    elements
}

fn collect_elements(node: &NodeRef, scale_factor: f64, elements: &mut Vec<AccessibleElement>) {
    for child in node.filtered_children(common_filter) {
        match accessible_element(&child, scale_factor) {
            Some(element) => {
                elements.push(element);
                collect_controls(&child, scale_factor, elements);
            }
            None => collect_elements(&child, scale_factor, elements),
        }
    }
}

/// The controls among the descendants of an element, which stay elements of their own.
fn collect_controls(node: &NodeRef, scale_factor: f64, elements: &mut Vec<AccessibleElement>) {
    for child in node.filtered_children(common_filter) {
        if is_control(&child)
            && let Some(element) = accessible_element(&child, scale_factor)
        {
            elements.push(element);
        }
        collect_controls(&child, scale_factor, elements);
    }
}

/// Whether a node is something to act on, such as a button, a slider or a text input. A
/// disabled button counts, so that VoiceOver reads it as dimmed.
fn is_control(node: &NodeRef) -> bool {
    node.is_clickable(&common_filter)
        || node.supports_increment(&common_filter)
        || node.supports_decrement(&common_filter)
        || node.is_text_input()
        || (node.is_disabled() && is_button_role(node.role()))
}

/// The roles of the nodes that read as buttons, which are disabled when they have no action.
fn is_button_role(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::Tab
            | Role::CheckBox
            | Role::RadioButton
            | Role::Switch
            | Role::ComboBox
    )
}

fn accessible_element(node: &NodeRef, scale_factor: f64) -> Option<AccessibleElement> {
    let clickable = node.is_clickable(&common_filter);
    let adjustable =
        node.supports_increment(&common_filter) || node.supports_decrement(&common_filter);
    let text_input = node.is_text_input();
    let interactive = is_control(node);
    let static_text = !interactive && is_text_role(node.role());
    if !interactive && !static_text && node.role() != Role::Image {
        return None;
    }

    let value = node.value().filter(|value| !value.is_empty());
    let mut label = node.label().unwrap_or_default();
    if label.is_empty() && interactive && !text_input {
        label = descendant_text(node);
    }
    if label.is_empty() && value.is_none() && !interactive {
        return None;
    }
    let pixels = node.bounding_box()?;
    let bounds = Rect::new(
        pixels.x0 / scale_factor,
        pixels.y0 / scale_factor,
        pixels.x1 / scale_factor,
        pixels.y1 / scale_factor,
    );

    let traits = ElementTraits {
        button: (is_button_role(node.role()) && (clickable || node.is_disabled()))
            || (clickable
                && matches!(
                    node.role(),
                    Role::ListItem | Role::TreeItem | Role::Cell | Role::GenericContainer
                )),
        link: node.role() == Role::Link,
        header: node.role() == Role::Heading,
        selected: node.is_selected() == Some(true) || node.toggled() == Some(Toggled::True),
        not_enabled: node.is_disabled(),
        adjustable,
        search_field: node.role() == Role::SearchInput,
        static_text,
        image: node.role() == Role::Image,
    };
    let activation = if clickable {
        Some(Action::Click)
    } else if text_input {
        Some(Action::Focus)
    } else {
        None
    };
    Some(AccessibleElement {
        node: node.locate().0,
        label,
        value,
        bounds,
        traits,
        activation,
    })
}

fn is_text_role(role: Role) -> bool {
    matches!(
        role,
        Role::Label | Role::TextRun | Role::Paragraph | Role::Heading | Role::Code | Role::Caption
    )
}

/// The text of the descendants of a node, which reads as the label of an element without one.
/// The controls inside it are elements of their own, so their text does not count.
fn descendant_text(node: &NodeRef) -> String {
    let mut words = Vec::new();
    collect_text(node, &mut words);
    words.join(" ")
}

fn collect_text(node: &NodeRef, words: &mut Vec<String>) {
    for child in node.filtered_children(common_filter) {
        if is_control(&child) {
            continue;
        }
        let text = child.label().or_else(|| child.value()).unwrap_or_default();
        if text.is_empty() {
            collect_text(&child, words);
        } else {
            words.push(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accesskit::{Node, TreeId, TreeInfo, TreeUpdate};
    use accesskit_consumer::Tree;

    fn node(role: Role, bounds: (f64, f64, f64, f64)) -> Node {
        let mut node = Node::new(role);
        node.set_bounds(Rect::new(bounds.0, bounds.1, bounds.2, bounds.3));
        node
    }

    fn tree() -> Tree {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![
            NodeId(1),
            NodeId(9),
            NodeId(2),
            NodeId(4),
            NodeId(5),
            NodeId(6),
        ]);

        let mut save = node(Role::Button, (0., 0., 44., 44.));
        save.set_label("Save");
        save.add_action(Action::Click);

        // A disabled button has no action, and reads as dimmed.
        let mut forward = node(Role::Button, (0., 0., 44., 44.));
        forward.set_label("Go Forward");
        forward.set_disabled();

        // A tab without a label of its own reads the text inside it, and its close button is
        // an element of its own.
        let mut tab = node(Role::Tab, (50., 0., 150., 44.));
        tab.add_action(Action::Click);
        tab.set_selected(true);
        tab.set_children(vec![NodeId(3), NodeId(8)]);
        let mut tab_text = node(Role::Label, (60., 10., 140., 30.));
        tab_text.set_value("main.rs");
        let mut close = node(Role::Button, (126., 12., 146., 32.));
        close.set_label("Close Tab");
        close.add_action(Action::Click);

        let mut group = node(Role::Group, (0., 50., 200., 100.));
        group.set_children(vec![NodeId(7)]);
        let mut status = node(Role::Label, (0., 50., 100., 70.));
        status.set_label("Ready");

        let mut hidden = node(Role::Button, (0., 100., 44., 144.));
        hidden.set_label("Hidden");
        hidden.add_action(Action::Click);
        hidden.set_hidden();

        let mut editor = node(Role::MultilineTextInput, (0., 150., 200., 400.));
        editor.set_label("Editor");

        Tree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root),
                    (NodeId(1), save),
                    (NodeId(2), tab),
                    (NodeId(3), tab_text),
                    (NodeId(4), group),
                    (NodeId(5), hidden),
                    (NodeId(6), editor),
                    (NodeId(7), status),
                    (NodeId(8), close),
                    (NodeId(9), forward),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
            true,
        )
    }

    #[test]
    fn elements_follow_the_tree_in_reading_order() {
        let tree = tree();
        let elements = accessible_elements(tree.state(), 1.);
        let summary = elements
            .iter()
            .map(|element| (element.node, element.label.as_str(), element.activation))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            [
                (NodeId(1), "Save", Some(Action::Click)),
                (NodeId(9), "Go Forward", None),
                (NodeId(2), "main.rs", Some(Action::Click)),
                (NodeId(8), "Close Tab", Some(Action::Click)),
                (NodeId(7), "Ready", None),
                (NodeId(6), "Editor", Some(Action::Focus)),
            ]
        );
        assert!(elements[0].traits.button);
        assert!(elements[1].traits.button && elements[1].traits.not_enabled);
        assert!(elements[2].traits.button && elements[2].traits.selected);
        assert!(elements[3].traits.button);
        assert!(elements[4].traits.static_text);
        assert_eq!(elements[2].bounds, Rect::new(50., 0., 150., 44.));
    }

    #[test]
    fn bounds_are_in_points() {
        let tree = tree();
        let elements = accessible_elements(tree.state(), 2.);
        assert_eq!(elements[2].bounds, Rect::new(25., 0., 75., 22.));
        assert_eq!(elements[5].bounds, Rect::new(0., 75., 100., 200.));
    }
}
