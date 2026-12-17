use gpui::{div, prelude::*, px, AnyElement, App, IntoElement, ParentElement, SharedString, Window};

use crate::theme;

/// A group box: a dim header and a thin bordered panel under it.
#[derive(IntoElement)]
pub struct Section {
    title: SharedString,
    children: Vec<AnyElement>,
}

impl Section {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Section { title: title.into(), children: vec![] }
    }
}

impl ParentElement for Section {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Section {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(div().h(px(16.)).flex().items_center().text_color(c.dim).child(self.title))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .children(self.children)
                    // the border is drawn over the padding, like the others: it adds nothing to the size
                    .child(div().absolute().inset_0().rounded(px(2.)).border_1().border_color(c.panel_line)),
            )
    }
}
