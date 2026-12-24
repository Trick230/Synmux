use gpui::{div, prelude::*, px, AnyElement, App, FontWeight, IntoElement, ParentElement, SharedString, Window};

use crate::app::theme;

/// A group box: a bold header (none when the title is empty) and a thin bordered panel under it.
#[derive(IntoElement)]
pub struct Section {
    title: SharedString,
    min_height: f32, // of the panel
    children: Vec<AnyElement>,
}

impl Section {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Section { title: title.into(), min_height: 0., children: vec![] }
    }

    /// The panel alone, with neither header nor border.
    pub fn panel() -> Self {
        Section::new("")
    }

    pub fn min_height(mut self, height: f32) -> Self {
        self.min_height = height;
        self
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
        let framed = !self.title.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .when(framed, |d| d.child(div().h(px(16.)).flex().items_center().font_weight(FontWeight::SEMIBOLD).text_color(c.text).child(self.title)))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .py(px(10.))
                    .when(framed, |d| d.px(px(10.)).rounded(px(theme::RADIUS)).bg(c.edit))
                    .when(self.min_height > 0., |d| d.min_h(px(self.min_height)))
                    .children(self.children)
                    // the border is drawn over the padding, like the others: it adds nothing to the size
                    .when(framed, |d| d.child(div().absolute().inset_0().rounded(px(theme::RADIUS)).border_1().border_color(c.panel_line))),
            )
    }
}
