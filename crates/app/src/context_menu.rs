//! Right-click menus: a wrapper widget that opens a list of actions under
//! the pointer.
//!
//! iced has no context menu, and `mouse_area::on_right_press` carries no
//! position, which inside a `scrollable` would be in the content's
//! coordinates anyway. So the menu is an overlay, like a tooltip's: the
//! overlay gets the scroll translation and lands under the pointer wherever
//! the wrapped widget sits.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

use iced::advanced::widget::{Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::widget::{button, column, container, row, rule, scrollable, text};
use iced::{Center, Element, Event, Fill, Length, Point, Rectangle, Renderer, Size, Theme, Vector, keyboard, window};

use crate::{Message, theme, ui};

/// How wide a menu is. Longer labels are cut at the edge.
const WIDTH: f32 = 240.0;

/// One line of a right-click menu.
#[derive(Debug, Clone)]
pub enum Entry<'a> {
    /// Something to do. Without a message it is shown greyed out.
    Item {
        /// A Lucide code point from [`crate::icons`].
        icon: char,
        label: Cow<'a, str>,
        message: Option<Message>,
        /// Drawn in red: it removes something.
        danger: bool,
    },
    /// A thin line between groups of items.
    Separator,
}

impl<'a> Entry<'a> {
    /// An item that sends `message` when picked.
    pub fn item(icon: char, label: impl Into<Cow<'a, str>>, message: Message) -> Self {
        Self::maybe(icon, label, Some(message))
    }

    /// An item that is greyed out while `message` is `None`.
    pub fn maybe(icon: char, label: impl Into<Cow<'a, str>>, message: Option<Message>) -> Self {
        Entry::Item {
            icon,
            label: label.into(),
            message,
            danger: false,
        }
    }

    /// The same item, drawn in red.
    #[must_use]
    pub fn danger(self) -> Self {
        match self {
            Entry::Item {
                icon, label, message, ..
            } => Entry::Item {
                icon,
                label,
                message,
                danger: true,
            },
            Entry::Separator => Entry::Separator,
        }
    }

    /// The item's label; empty for a separator.
    #[cfg(test)]
    pub fn label(&self) -> &str {
        match self {
            Entry::Item { label, .. } => label,
            Entry::Separator => "",
        }
    }

    /// Whether the item can be picked.
    #[cfg(test)]
    pub fn enabled(&self) -> bool {
        matches!(self, Entry::Item { message: Some(_), .. })
    }
}

/// `content`, with the menu `entries` builds opening under the pointer on a
/// right click. `key` names what the menu is for, such as an app id: when
/// the widget in this place starts showing something else, an open menu
/// closes instead of acting on it. `entries` runs only while the menu is
/// open, so wrapping many widgets costs little.
pub fn context_menu<'a, F>(key: u64, content: impl Into<Element<'a, Message>>, entries: F) -> Element<'a, Message>
where
    F: Fn() -> Vec<Entry<'a>> + 'a,
{
    Element::new(ContextMenu {
        content: content.into(),
        entries,
        key,
        menu: None,
    })
}

struct ContextMenu<'a, F> {
    content: Element<'a, Message>,
    entries: F,
    key: u64,
    /// The menu, built the first time this frame needs it.
    menu: Option<Element<'a, Message>>,
}

/// Where the menu is open, in the wrapped widget's coordinates, and the
/// key it was opened for.
#[derive(Debug, Default)]
struct State {
    open: Option<(Point, u64)>,
    /// [`shape`] of the entries the open menu last showed.
    shape: Option<u64>,
}

impl<'a, F> Widget<Message, Theme, Renderer> for ContextMenu<'a, F>
where
    F: Fn() -> Vec<Entry<'a>>,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    /// The content's tree, and the menu's while it is open.
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content), Tree::empty()]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.children[0].diff(&self.content);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) = event
            && let Some(at) = cursor.position_over(layout.bounds())
        {
            *tree.state.downcast_mut::<State>() = State {
                open: Some((at, self.key)),
                shape: None,
            };
            // A menu built for the last place it opened would be stale.
            self.menu = None;
            shell.capture_event();
            shell.invalidate_layout();
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        let Tree { state, children, .. } = tree;
        let state = state.downcast_mut::<State>();
        let (content_tree, menu_tree) = children.split_at_mut(1);
        let content =
            self.content
                .as_widget_mut()
                .overlay(&mut content_tree[0], layout, renderer, viewport, translation);

        let menu = match state.open {
            Some((at, key)) if key == self.key => {
                let menu = self.menu.get_or_insert_with(|| {
                    let entries = (self.entries)();
                    let shape = shape(&entries);
                    if state.shape.replace(shape).is_some_and(|old| old != shape) {
                        // iced keeps a button's state by its place in the
                        // tree, so a press on "Pause" would survive a
                        // download finishing and its release would pick the
                        // "Play" now in that place. A fresh tree drops it.
                        menu_tree[0] = Tree::empty();
                    }
                    view(entries)
                });
                menu_tree[0].diff(&*menu);
                Some(overlay::Element::new(Box::new(Menu {
                    state,
                    tree: &mut menu_tree[0],
                    menu,
                    at: at + translation,
                })))
            }
            Some(_) => {
                // This place now shows something else: the menu was for
                // what was here before.
                state.open = None;
                None
            }
            None => None,
        };
        match (content, menu) {
            (None, None) => None,
            (Some(only), None) | (None, Some(only)) => Some(only),
            (Some(content), Some(menu)) => Some(overlay::Group::with_children(vec![content, menu]).overlay()),
        }
    }
}

/// The open menu, drawn over everything else.
struct Menu<'a, 'b> {
    state: &'b mut State,
    tree: &'b mut Tree,
    menu: &'b mut Element<'a, Message>,
    /// The pointer when it opened, in window coordinates.
    at: Point,
}

impl Menu<'_, '_> {
    fn close(&mut self, shell: &mut Shell<'_, Message>) {
        self.state.open = None;
        shell.invalidate_layout();
        shell.request_redraw();
    }
}

impl overlay::Overlay<Message, Theme, Renderer> for Menu<'_, '_> {
    fn layout(&mut self, renderer: &Renderer, bounds: Size) -> layout::Node {
        let node = self
            .menu
            .as_widget_mut()
            .layout(self.tree, renderer, &layout::Limits::new(Size::ZERO, bounds));
        let at = place(self.at, node.size(), bounds);
        node.move_to(at)
    }

    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        let inside = cursor.is_over(layout.bounds());
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) => {
                self.close(shell);
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::ButtonPressed(button)) if !inside => {
                self.close(shell);
                // A right click elsewhere goes on, so it can open that
                // place's menu at once; any other click only closes this one.
                if *button != mouse::Button::Right {
                    shell.capture_event();
                }
                return;
            }
            // The menu belongs where the pointer was; scrolling moves that away.
            Event::Mouse(mouse::Event::WheelScrolled { .. }) if !inside => {
                self.close(shell);
                return;
            }
            Event::Window(window::Event::Resized(_)) => {
                self.close(shell);
                return;
            }
            _ => {}
        }
        self.menu.as_widget_mut().update(
            self.tree,
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            &layout.bounds(),
        );
        // A button captures the release that picks it.
        let picked = shell.is_event_captured()
            && matches!(event, Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)));
        if picked {
            self.close(shell);
        } else if inside && matches!(event, Event::Mouse(mouse::Event::ButtonPressed(_))) {
            // Keeps presses on the menu's padding and separators off the page.
            shell.capture_event();
        }
    }

    fn mouse_interaction(&self, layout: Layout<'_>, cursor: mouse::Cursor, renderer: &Renderer) -> mouse::Interaction {
        self.menu
            .as_widget()
            .mouse_interaction(self.tree, layout, cursor, &layout.bounds(), renderer)
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        self.menu
            .as_widget()
            .draw(self.tree, renderer, theme, style, layout, cursor, &layout.bounds());
    }
}

/// Where a menu of `size` goes for a click at `at` in a window of
/// `viewport`: below and right of the pointer, or above or left of it when
/// it wouldn't fit, and never past the window's edges.
pub fn place(at: Point, size: Size, viewport: Size) -> Point {
    let axis = |at: f32, size: f32, room: f32| {
        let start = if at + size <= room {
            at
        } else if at >= size {
            at - size
        } else {
            room - size
        };
        start.max(0.0)
    };
    Point::new(
        axis(at.x, size.width, viewport.width),
        axis(at.y, size.height, viewport.height),
    )
}

/// A hash of what `entries` offer, to tell when the actions in a menu change
/// while it is open.
fn shape(entries: &[Entry<'_>]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for entry in entries {
        match entry {
            Entry::Item {
                icon,
                label,
                message,
                danger,
            } => (icon, label, message.is_some(), danger).hash(&mut hasher),
            Entry::Separator => 0u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// The menu's card and its items.
fn view(entries: Vec<Entry<'_>>) -> Element<'_, Message> {
    let items = entries.into_iter().map(|entry| match entry {
        Entry::Item {
            icon,
            label,
            message,
            danger,
        } => button(
            row![
                ui::icon(icon, 14),
                ui::one_line(text(label).size(theme::META).font(theme::MEDIUM)),
            ]
            .spacing(10)
            .align_y(Center),
        )
        .width(Fill)
        .padding([6, 10])
        .style(theme::menu_item(danger))
        .on_press_maybe(message)
        .into(),
        Entry::Separator => container(rule::horizontal(1)).padding([4, 6]).into(),
    });
    // A game with many launch options can make a menu taller than the
    // window; the overlay's limits cap the height and the rest scrolls.
    container(scrollable(column(items).width(WIDTH)).style(crate::friends::thin_scrollbar))
        .padding(4)
        .style(theme::menu)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Size = Size::new(1000.0, 800.0);
    const MENU: Size = Size::new(240.0, 300.0);

    #[test]
    fn opens_below_and_right_of_the_pointer() {
        assert_eq!(place(Point::new(100.0, 100.0), MENU, WINDOW), Point::new(100.0, 100.0));
    }

    #[test]
    fn flips_left_at_the_right_edge() {
        assert_eq!(place(Point::new(900.0, 100.0), MENU, WINDOW), Point::new(660.0, 100.0));
    }

    #[test]
    fn flips_up_at_the_bottom_edge() {
        assert_eq!(place(Point::new(100.0, 700.0), MENU, WINDOW), Point::new(100.0, 400.0));
    }

    #[test]
    fn stays_inside_at_the_top_left() {
        assert_eq!(place(Point::new(0.0, 0.0), MENU, WINDOW), Point::new(0.0, 0.0));
    }

    #[test]
    fn a_menu_taller_than_the_window_starts_at_its_top() {
        let tall = Size::new(240.0, 900.0);
        assert_eq!(place(Point::new(100.0, 400.0), tall, WINDOW).y, 0.0);
    }

    #[test]
    fn a_flip_never_goes_past_the_left_edge() {
        let narrow = Size::new(300.0, 800.0);
        assert_eq!(place(Point::new(200.0, 10.0), MENU, narrow).x, 60.0);
    }
}
