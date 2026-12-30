//! `FirstRunBlank` in its `BlankState`: Home with no projects, over `BlankArt`'s first-run strokes.

use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, Context, Corners, DevicePixels, Div, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, RenderImage, Stateful, Styled as _,
    SvgSize, Task, WeakEntity, Window, canvas, div, linear_color_stop, linear_gradient, relative,
    size,
};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::Tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::FirstRun;
use super::{Dashboard, Go, Mode, add_project, kbd, on_click, open_onboarding};
use crate::navigation::Navigation;
use crate::navigation::SettingsSection as Section;

const ART: &str = include_str!("first-run.svg");
/// The art's one stroke colour; the page's ink takes its place, as the mask's fill does.
const STROKE: &str = "#2b352e";
const ASPECT: f32 = 1440.0 / 940.0;
/// `FADE.pane`'s stops: (position, surface opacity).
const FADE: [(f32, f32); 4] = [(0.0, 1.0), (0.12, 1.0), (0.46, 0.72), (0.78, 0.0)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtKey {
    width: i32,
    height: i32,
    ink: u32,
}

/// The art rasterized at the size it last painted. A resize keeps drawing the old raster, scaled,
/// until the new one lands, so no frame rasterizes and the atlas holds one size at a time.
#[derive(Default)]
pub struct Art {
    image: Option<(ArtKey, Arc<RenderImage>)>,
    wanted: Option<ArtKey>,
    /// Replaced rasters, dropped from the atlas on the next render.
    stale: Vec<Arc<RenderImage>>,
    _raster: Option<Task<()>>,
}

impl Art {
    /// Frees what Home no longer shows: replaced rasters, and all of it once projects exist.
    pub fn release(&mut self, keep: bool, window: &mut Window) {
        if !keep {
            self.wanted = None;
            self.stale.extend(self.image.take().map(|(_, image)| image));
        }
        for image in self.stale.drain(..) {
            let _ = window.drop_image(image);
        }
    }
}

/// `ART_INK`: ink 88% toward the surface.
fn art_ink(t: &Tokens) -> u32 {
    let (ink, surface) = (t.ink.to_rgb(), t.surface.to_rgb());
    let mix = |a: f32, b: f32| ((a * 0.88 + b * 0.12) * 255.0).round() as u32;
    (mix(ink.r, surface.r) << 16) | (mix(ink.g, surface.g) << 8) | mix(ink.b, surface.b)
}

impl Dashboard {
    fn raster_art(&mut self, key: ArtKey, cx: &mut Context<Self>) {
        if self.art.wanted == Some(key) {
            return;
        }
        self.art.wanted = Some(key);
        let renderer = cx.svg_renderer();
        let svg = ART.replace(STROKE, &format!("#{:06x}", key.ink));
        let raster = cx.background_spawn(async move {
            let parsed = renderer.parse_svg(svg.as_bytes()).ok()?;
            let at = size(DevicePixels(key.width), DevicePixels(key.height));
            renderer.render_parsed(&parsed, SvgSize::ExactSize(at)).ok()
        });
        self.art._raster = Some(cx.spawn(async move |this, cx| {
            let Some(image) = raster.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.art.wanted == Some(key) {
                    this.art
                        .stale
                        .extend(this.art.image.replace((key, image)).map(|(_, old)| old));
                    cx.notify();
                }
            });
        }));
    }

    /// `BlankArt fade="pane"`: the strokes along the bottom, faded out toward the copy.
    fn art(&self, t: Tokens, cx: &mut Context<Self>) -> Div {
        let (image, wanted, ink) = (self.art.image.clone(), self.art.wanted, art_ink(&t));
        let me = cx.weak_entity();
        let strokes = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let scale = window.scale_factor();
                // Rastered at the device pixels it covers, so the hairlines are not resampled.
                let bounds = window.pixel_snap_bounds(bounds);
                let key = ArtKey {
                    width: (f32::from(bounds.size.width) * scale).round() as i32,
                    height: (f32::from(bounds.size.height) * scale).round() as i32,
                    ink,
                };
                if let Some((cached, image)) = &image
                    && cached.ink == ink
                {
                    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
                    hyprlayer_ui::theme::note_first_run_art(cached.ink, cx);
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        Corners::default(),
                        image.clone(),
                        0,
                        false,
                    );
                }
                if wanted != Some(key) && key.width > 0 && key.height > 0 {
                    let me = me.clone();
                    cx.defer(move |cx| {
                        let _ = me.update(cx, |d, cx| d.raster_art(key, cx));
                    });
                }
            },
        )
        .size_full();
        let strokes = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .aspect_ratio(ASPECT)
            .child(strokes);
        let fade = FADE.windows(2).map(|pair| {
            let [(from, a), (to, b)] = [pair[0], pair[1]];
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(from))
                .w(relative(to - from))
                .bg(linear_gradient(
                    90.0,
                    linear_color_stop(t.surface.opacity(a), 0.0),
                    linear_color_stop(t.surface.opacity(b), 1.0),
                ))
        });
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(tracked("firstrun:art", strokes))
            .children(fade)
    }

    pub(super) fn first_run(&self, f: &FirstRun, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        let nav = &self.nav;
        let open: Go = Arc::new(|n, window, cx| add_project(n, Mode::Disk, None, window, cx));
        let clone: Go = Arc::new(|n, window, cx| add_project(n, Mode::Clone, None, window, cx));
        let servers: Go = Arc::new(|n, _, cx| n.open_settings(Section::Servers, None, cx));
        let actions = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(cta(
                "firstrun:open",
                "Open a project",
                Key::FolderOpen,
                true,
                t,
                nav,
                open,
            ))
            .child(cta(
                "firstrun:clone",
                "Clone a repository",
                Key::Branch,
                false,
                t,
                nav,
                clone,
            ))
            .child(cta(
                "firstrun:connect",
                "Connect a server",
                Key::Server,
                false,
                t,
                nav,
                servers,
            ));
        let items: Vec<AnyElement> = [(&f.open_chord, "open"), (&f.settings_chord, "settings")]
            .into_iter()
            .filter_map(|(chord, what)| {
                chord.clone().map(|c| {
                    div()
                        .flex()
                        .items_center()
                        .child(kbd(c, t))
                        .child(format!(" {what}"))
                        .into_any_element()
                })
            })
            .collect();
        let mut hint = div()
            .mt(zpx(26.0))
            .flex()
            .items_center()
            .typed(Type::Ui)
            .text_color(t.ink_dim);
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                hint = hint.child(" · ");
            }
            hint = hint.child(item);
        }
        let finish = f.finish_setup.then(|| {
            let label = super::model::finish_setup_label(&f.setup_steps);
            let el = div()
                .id("firstrun:finish-setup")
                .relative()
                .self_start()
                .mt(zpx(24.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink).underline())
                .child(label)
                .child(icon(Key::ArrowRight, Size::Xs));
            let go: Go = Arc::new(|n, _, cx| open_onboarding(n, cx));
            tracked("firstrun:finish-setup", on_click(el, nav, go))
        });
        let copy = div()
            .relative()
            .flex()
            .flex_col()
            .max_w(zpx(760.0))
            .px(zpx(96.0))
            .child(tracked(
                "firstrun:version",
                div()
                    .relative()
                    .mb(zpx(22.0))
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .child(f.version.clone()),
            ))
            .child(tracked(
                "firstrun:title",
                div()
                    .relative()
                    .mb(zpx(18.0))
                    .typed(Type::Display)
                    .text_color(t.ink)
                    .child(div().child("Nothing"))
                    .child(div().child("running yet.")),
            ))
            .child(tracked(
                "firstrun:lede",
                div()
                    .relative()
                    .mb(zpx(30.0))
                    .max_w(zpx(520.0))
                    .typed(Type::BodyLg)
                    .text_color(t.ink_dim)
                    .child(
                        "Point Hyprlayer at a repository and it opens a worktree, a chat and a \
                         terminal for every piece of work you start.",
                    ),
            ))
            .child(actions)
            .child(tracked("firstrun:hint", hint.relative()))
            .children(finish);
        let page = div()
            .id("firstrun")
            .relative()
            .flex()
            .size_full()
            .min_h(zpx(560.0))
            .items_center()
            .overflow_hidden()
            .bg(t.surface)
            .child(self.art(t, cx))
            .child(tracked("firstrun:copy", copy));
        tracked("firstrun", page).into_any_element()
    }
}

/// `BlankState`'s 38px call to action: the filled primary, or the ghost on `panel/70`.
fn cta(
    id: &'static str,
    label: &'static str,
    key: Key,
    primary: bool,
    t: Tokens,
    nav: &WeakEntity<Navigation>,
    go: Go,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(8.0))
        .h(zpx(38.0))
        .rounded(zpx(3.0))
        .border_1()
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer();
    let styled = if primary {
        base.px(zpx(16.0))
            .border_color(t.accent)
            .bg(t.accent)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover))
    } else {
        base.px(zpx(15.0))
            .border_color(t.edge)
            .bg(t.panel.opacity(0.7))
            .text_color(t.ink_2)
            .hover(move |s| s.bg(t.edge.opacity(0.6)))
    };
    let el = styled.child(icon(key, Size::Sm)).child(label);
    tracked(id, on_click(el, nav, go))
}
