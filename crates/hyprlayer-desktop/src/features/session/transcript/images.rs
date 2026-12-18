use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ObjectFit, ParentElement as _, Pixels, RenderImage, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, WeakEntity,
    Window, canvas, div, img, linear_color_stop, linear_gradient, px,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::runtime::image_paths;
use hyprlayer_core::runtime::image_scale::{ImageFit, ScaleError};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::SessionImage;
use hyprlayer_ui::dialog::{Size as DialogSize, sized};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::super::rows::{Body, Row, Status, Tool};
use super::Transcript;
use super::image_cache::{self, Fetched, ImageCache, PREVIEW_MAX_H, PREVIEW_MAX_W, THUMB_H, Tier};
use crate::effects::{self, Effect};

const MAX_FETCHES: usize = 3;
const TEMP_LIFETIME: std::time::Duration = std::time::Duration::from_secs(3600);

type Step = dyn Fn(isize, &mut Window);

#[derive(Clone, Copy)]
struct Dims {
    width: u32,
    height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Failure {
    Missing,
    TooLarge(u64),
    Unsupported,
    Unreferenced,
    ServerTooOld,
    Undecodable,
    Unavailable,
}

impl Failure {
    fn retryable(&self) -> bool {
        !matches!(self, Self::TooLarge(_))
    }

    fn label(&self) -> String {
        match self {
            Self::Missing => "File not found".into(),
            Self::TooLarge(0) => "Image too large to preview".into(),
            Self::TooLarge(bytes) => {
                format!("Image too large to preview ({:.1} MB)", *bytes as f64 / 1e6)
            }
            Self::Unsupported => "Can't preview this kind of image".into(),
            Self::Unreferenced => "Not named in this session".into(),
            Self::ServerTooOld => "Update the server to show images".into(),
            Self::Undecodable => "Couldn't decode the image".into(),
            Self::Unavailable => "Couldn't load the image".into(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::TooLarge(_) => "tooLarge",
            Self::Unsupported => "unsupported",
            Self::Unreferenced => "unreferenced",
            Self::ServerTooOld => "serverTooOld",
            Self::Undecodable => "undecodable",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Default)]
pub(super) struct Images {
    dims: HashMap<String, Dims>,
    failed: HashMap<(String, Tier), Failure>,
    loading: HashSet<(String, Tier)>,
    minimized: HashSet<String>,
    named_in_replies: HashSet<String>,
    awaiting_view: Rc<Cell<bool>>,
    lightbox: Rc<Cell<Option<(usize, usize)>>>,
    opener: Option<(String, FocusHandle)>,
    strips: HashMap<String, ScrollHandle>,
    scale: u32,
    retries: u32,
    row_width: Rc<Cell<f32>>,
}

impl Images {
    fn failure(&self, path: &str, tier: Tier) -> Option<Failure> {
        self.failed.get(&(path.to_string(), tier)).cloned()
    }

    fn card_failure(&self, path: &str) -> Option<Failure> {
        self.failure(path, Tier::Preview)
            .or_else(|| self.failure(path, Tier::Thumb))
    }

    pub(super) fn retries(&self) -> u32 {
        self.retries
    }

    pub(super) fn awaiting_view(&self) -> bool {
        self.awaiting_view.get()
    }

    pub(super) fn bubble_fit(&self) -> Option<f32> {
        let row = self.row_width.get();
        (row > 0.).then_some(row * BUBBLE_SHARE - BUBBLE_INSET)
    }

    pub(super) fn row_measure(&self, this: WeakEntity<Transcript>) -> AnyElement {
        let row_width = self.row_width.clone();
        canvas(
            move |bounds, window, cx| {
                let width = f32::from(bounds.size.width) * BASE_REM / f32::from(window.rem_size());
                if (row_width.get() - width).abs() > 0.5 {
                    row_width.set(width);
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    pub(super) fn begin_frame(&mut self, scale: f32) {
        self.awaiting_view.set(false);
        self.scale = image_cache::scale_key(scale);
    }

    pub(super) fn note_rows(&mut self, rows: &[Row]) {
        self.named_in_replies = rows
            .iter()
            .filter_map(|row| match &row.body {
                Body::Assistant {
                    text,
                    streaming: false,
                    ..
                } => Some(in_text(text)),
                _ => None,
            })
            .flatten()
            .collect();
    }

    pub(super) fn of_tool(&self, tool: &Tool) -> Option<String> {
        read_image(tool).filter(|path| !self.named_in_replies.contains(path))
    }

    pub(super) fn lightbox_dump(&self) -> Value {
        self.lightbox.get().map_or(
            Value::Null,
            |(at, count)| json!({ "index": at, "count": count }),
        )
    }

    pub(super) fn strips_dump(&self) -> Value {
        self.strips
            .iter()
            .map(|(id, handle)| {
                (
                    id.clone(),
                    json!({
                        "scrolled": -f32::from(handle.offset().x),
                        "overflow": f32::from(handle.max_offset().x),
                    }),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    pub(super) fn dump(&self, session: &str, cx: &App) -> Value {
        let mut paths: Vec<&String> = self
            .dims
            .keys()
            .chain(self.failed.keys().map(|(path, _)| path))
            .chain(self.loading.iter().map(|(path, _)| path))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        paths.sort();
        json!(
            paths
                .into_iter()
                .map(|path| {
                    let full = self.failure(path, Tier::Full);
                    let mut entry = match (
                        self.card_failure(path).as_ref(),
                        self.dims.get(path),
                        full.as_ref(),
                    ) {
                        (Some(f), _, _) | (None, None, Some(f)) => {
                            json!({ "state": "failed", "reason": f.key(), "label": f.label() })
                        }
                        (None, Some(d), _) => json!({
                            "state": "shown",
                            "width": d.width,
                            "height": d.height,
                        }),
                        (None, None, None) => json!({ "state": "loading" }),
                    };
                    entry["fullFailure"] = json!(full.as_ref().map(Failure::key));
                    entry["path"] = json!(path);
                    entry["minimized"] = json!(self.minimized.contains(path));
                    entry["cached"] = json!(ImageCache::tiers(cx, session, path));
                    entry
                })
                .collect::<Vec<_>>()
        )
    }
}

pub(super) const BUBBLE_SHARE: f32 = 0.85;
const BUBBLE_INSET: f32 = 30.;

pub(super) fn in_text(text: &str) -> Vec<String> {
    image_paths::in_text(text)
}

pub(super) fn deduped(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

fn read_image(tool: &Tool) -> Option<String> {
    if tool.name != "Read" || tool.status != Status::Done {
        return None;
    }
    let input: Value = serde_json::from_str(&tool.input).ok()?;
    let path = input.get("file_path")?.as_str()?;
    image_paths::is_image_path(path).then(|| path.to_string())
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn fit(width: u32, height: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (max_w / w).min(max_h / h).min(1.);
    (w * scale, h * scale)
}

fn in_view(bounds: Bounds<Pixels>, view: Bounds<Pixels>, strip: Option<Bounds<Pixels>>) -> bool {
    bounds.intersects(&view) && strip.is_none_or(|strip| bounds.intersects(&strip))
}

fn near(bounds: Bounds<Pixels>, view: Bounds<Pixels>, strip: Option<Bounds<Pixels>>) -> bool {
    let margin = view.size.height;
    let vertical = bounds.bottom() > view.top() - margin && bounds.top() < view.bottom() + margin;
    let horizontal = strip.is_none_or(|strip| {
        let margin = strip.size.width;
        bounds.right() > strip.left() - margin && bounds.left() < strip.right() + margin
    });
    vertical && horizontal
}

fn failure_of(answer: Result<SessionImage, WireError>) -> Result<Fetched, Failure> {
    match answer {
        Ok(SessionImage::Found {
            data,
            width,
            height,
            ..
        }) => B64
            .decode(data.as_bytes())
            .map(|bytes| Fetched {
                bytes,
                width,
                height,
            })
            .map_err(|_| Failure::Undecodable),
        Ok(SessionImage::Missing) => Err(Failure::Missing),
        Ok(SessionImage::TooLarge { bytes }) => Err(Failure::TooLarge(bytes)),
        Ok(SessionImage::Unsupported) => Err(Failure::Unsupported),
        Ok(SessionImage::Unreferenced) => Err(Failure::Unreferenced),
        Err(_) => Err(Failure::Unavailable),
    }
}

impl Transcript {
    fn session_key(&self, cx: &App) -> Arc<str> {
        Arc::from(self.model.read(cx).id().to_string())
    }

    fn image_key(&self, path: &str, tier: Tier, cx: &App) -> image_cache::Key {
        image_cache::Key {
            session: self.session_key(cx),
            path: Arc::from(path),
            tier,
            scale: self.images.scale.max(100),
        }
    }

    fn cached_image(
        &self,
        path: &str,
        tier: Tier,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let key = self.image_key(path, tier, cx);
        ImageCache::peek(cx, &key)
    }

    fn pin_probe(
        &self,
        path: &str,
        tier: Tier,
        strip: Option<ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = self.image_key(path, tier, cx);
        let owner = cx.entity_id();
        let scroll = self.scroll.clone();
        canvas(
            move |bounds, _, cx| {
                if in_view(
                    bounds,
                    scroll.bounds(),
                    strip.as_ref().map(ScrollHandle::bounds),
                ) {
                    ImageCache::pin(cx, &key, owner);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }

    pub(super) fn image_cards(
        &mut self,
        owner: &str,
        paths: &[String],
        under_tool: bool,
        thumbs: bool,
        fit_within: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let paths: Rc<[String]> = deduped(paths.iter().cloned()).into();
        let body = match &*paths {
            [] => return None,
            [path] if !thumbs => self.image_card(owner, path, fit_within, cx),
            _ => self.image_gallery(owner, &paths, cx),
        };
        Some(
            div()
                .mt(zpx(8.))
                .when(under_tool, |el| el.pl(zpx(16.)))
                .child(body)
                .into_any_element(),
        )
    }

    fn caption_toggle(
        &self,
        id: String,
        minimized_key: String,
        name: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let minimized = self.images.minimized.contains(&minimized_key);
        let toggle = div()
            .id(SharedString::from(id.clone()))
            .flex()
            .items_center()
            .gap(zpx(4.))
            .min_w_0()
            .cursor_pointer()
            .text_color(t.ink_dim)
            .hover(move |s| s.text_color(t.ink))
            .tooltip(move |window, cx| {
                Tooltip::new(if minimized { "Expand" } else { "Minimize" }).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_image(&minimized_key, cx);
            }))
            .child(icon(
                if minimized {
                    Key::ChevronRight
                } else {
                    Key::ChevronDown
                },
                Size::Xs,
            ))
            .child(icon(Key::Image, Size::Xs))
            .child(div().min_w_0().truncate().text_color(t.ink).child(name));
        tracked(id, toggle).into_any_element()
    }

    fn image_gallery(
        &mut self,
        owner: &str,
        paths: &Rc<[String]>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("gallery:{owner}");
        let minimized = self.images.minimized.contains(&id);
        let header = (paths.len() > 1).then(|| {
            div()
                .flex()
                .items_center()
                .h(zpx(18.))
                .max_w(zpx(PREVIEW_MAX_W))
                .typed(Type::Ui)
                .child(self.caption_toggle(
                    format!("{id}#toggle"),
                    id.clone(),
                    format!("{} images", paths.len()),
                    cx,
                ))
        });
        let minimized = minimized && header.is_some();
        let strip = (!minimized).then(|| {
            let handle = self.images.strips.entry(id.clone()).or_default().clone();
            let thumbs: Vec<AnyElement> = paths
                .iter()
                .enumerate()
                .map(|(at, path)| self.image_thumb(owner, paths, at, path, &handle, cx))
                .collect();
            let scrolled = -f32::from(handle.offset().x);
            let overflow = f32::from(handle.max_offset().x);
            let t = tokens(cx);
            let fade = |left: bool| {
                let (from, to) = match left {
                    true => (t.panel, t.panel.opacity(0.)),
                    false => (t.panel.opacity(0.), t.panel),
                };
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(zpx(32.))
                    .map(|el| if left { el.left_0() } else { el.right_0() })
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(from, 0.),
                        linear_color_stop(to, 1.),
                    ))
            };
            div()
                .relative()
                .w_full()
                .child(
                    div()
                        .id(SharedString::from(format!("{id}#strip")))
                        .w_full()
                        .flex()
                        .overflow_x_scroll()
                        .track_scroll(&handle)
                        .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
                        .child(div().flex_none().flex().gap(zpx(8.)).children(thumbs)),
                )
                .when(scrolled > 0.5, |el| el.child(fade(true)))
                .when(overflow - scrolled > 0.5, |el| el.child(fade(false)))
                .child({
                    let this = cx.weak_entity();
                    canvas(
                        move |_, _, cx| {
                            if (f32::from(handle.max_offset().x) - overflow).abs() > 0.5 {
                                cx.defer(move |cx| {
                                    let _ = this.update(cx, |_, cx| cx.notify());
                                });
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full()
                })
        });
        let card = div()
            .id(SharedString::from(id.clone()))
            .flex()
            .flex_col()
            .gap(zpx(4.))
            .children(header)
            .children(strip);
        tracked(id, card).into_any_element()
    }

    fn image_thumb(
        &mut self,
        owner: &str,
        paths: &Rc<[String]>,
        at: usize,
        path: &str,
        strip: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = format!("image:{owner}:{path}#thumb");
        let frame = div()
            .id(SharedString::from(id.clone()))
            .flex_none()
            .h(zpx(THUMB_H))
            .rounded(zpx(6.))
            .overflow_hidden()
            .border_1()
            .border_color(t.edge)
            .bg(t.panel);
        let width = |dims: Option<Dims>| {
            dims.map_or(THUMB_H, |d| {
                (THUMB_H * d.width as f32 / d.height.max(1) as f32)
                    .clamp(THUMB_H / 2., PREVIEW_MAX_W)
            })
        };
        let frame = match self.images.failure(path, Tier::Thumb) {
            Some(failure) => {
                let retry = path.to_string();
                frame
                    .w(zpx(160.))
                    .p(zpx(8.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(zpx(2.))
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .tooltip({
                        let path = path.to_string();
                        move |window, cx| Tooltip::new(path.clone()).build(window, cx)
                    })
                    .when(failure.retryable(), |el| {
                        el.cursor_pointer().on_click(
                            cx.listener(move |this, _, _, cx| this.retry_image(&retry, cx)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(4.))
                            .child(icon(Key::Image, Size::Xs))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(t.ink)
                                    .child(file_name(path)),
                            ),
                    )
                    .child(div().min_w_0().truncate().child(failure.label()))
            }
            None => {
                let dims = self.images.dims.get(path).copied();
                let paths = paths.clone();
                let frame = frame
                    .w(zpx(width(dims)))
                    .relative()
                    .cursor_pointer()
                    .tab_index(0)
                    .when_some(
                        self.images
                            .opener
                            .as_ref()
                            .filter(|(opener, _)| *opener == id)
                            .map(|(_, handle)| handle),
                        |el, handle| el.track_focus(handle),
                    )
                    .hover(move |s| s.border_color(t.ink_dim).bg(t.edge.opacity(0.6)))
                    .focus_visible(move |s| s.border_color(t.ink_dim).bg(t.edge.opacity(0.6)))
                    .tooltip({
                        let label = match dims {
                            Some(d) => format!("{} · {}×{}", file_name(path), d.width, d.height),
                            None => file_name(path),
                        };
                        move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                    })
                    .on_key_down(cx.listener({
                        let (paths, id) = (paths.clone(), id.clone());
                        move |this, event: &KeyDownEvent, window, cx| {
                            let activates =
                                matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    && !event.keystroke.modifiers.modified();
                            if activates {
                                cx.stop_propagation();
                                this.open_from_thumb(&id, paths.clone(), at, window, cx);
                            }
                        }
                    }))
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |this, _, window, cx| {
                            this.open_from_thumb(&id, paths.clone(), at, window, cx);
                        }
                    }));
                match self.cached_image(path, Tier::Thumb, cx) {
                    Some(image) => frame
                        .child(img(image).size_full().object_fit(ObjectFit::Cover))
                        .child(self.pin_probe(path, Tier::Thumb, Some(strip.clone()), cx)),
                    None => {
                        self.images.awaiting_view.set(true);
                        frame.child(self.view_probe(
                            path.to_string(),
                            Tier::Thumb,
                            Some(strip.clone()),
                            cx,
                        ))
                    }
                }
            }
        };
        tracked(id, frame).into_any_element()
    }

    fn view_probe(
        &self,
        path: String,
        tier: Tier,
        strip: Option<ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        let scroll = self.scroll.clone();
        canvas(
            move |bounds, _, cx| {
                if near(
                    bounds,
                    scroll.bounds(),
                    strip.as_ref().map(ScrollHandle::bounds),
                ) {
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |this, cx| this.request_image(path, tier, cx));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    fn image_card(
        &mut self,
        owner: &str,
        path: &str,
        fit_within: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("image:{owner}:{path}");
        if let Some(failure) = self.images.failure(path, Tier::Preview) {
            return self.image_placeholder(&id, path, &failure, cx);
        }
        let minimized = self.images.minimized.contains(path);
        let body = (!minimized).then(|| self.image_preview(&id, path, fit_within, cx));
        let t = tokens(cx);
        let toggle = self.caption_toggle(
            format!("{id}#toggle"),
            path.to_string(),
            file_name(path),
            cx,
        );
        let external_path = path.to_string();
        let external_id = format!("{id}#external");
        let external = div()
            .id(SharedString::from(external_id.clone()))
            .flex_shrink_0()
            .p(zpx(2.))
            .rounded(zpx(3.))
            .cursor_pointer()
            .text_color(t.ink_dim)
            .hover(move |s| s.text_color(t.ink).bg(t.edge.opacity(0.6)))
            .tooltip(|window, cx| Tooltip::new("Open externally").build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_image_externally(&external_path, cx);
            }))
            .child(icon(Key::External, Size::Xs));
        let header = div()
            .flex()
            .items_center()
            .h(zpx(18.))
            .gap(zpx(6.))
            .max_w(zpx(PREVIEW_MAX_W))
            .typed(Type::Ui)
            .child(toggle)
            .when(self.images.dims.contains_key(path), |el| {
                el.child(tracked(external_id, external))
            });
        let card = div()
            .id(SharedString::from(id.clone()))
            .flex()
            .flex_col()
            .gap(zpx(4.))
            .child(header)
            .children(body);
        tracked(id, card).into_any_element()
    }

    fn image_preview(
        &mut self,
        id: &str,
        path: &str,
        fit_within: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let dims = self.images.dims.get(path).copied();
        let image = self.cached_image(path, Tier::Preview, cx);
        let max_w = fit_within.map_or(PREVIEW_MAX_W, |within| within.clamp(THUMB_H, PREVIEW_MAX_W));
        let (w, h) = dims.map_or((max_w, 96.), |d| {
            fit(d.width, d.height, max_w, PREVIEW_MAX_H)
        });
        let frame = div()
            .flex_none()
            .w(zpx(w))
            .max_w_full()
            .aspect_ratio(w / h)
            .rounded(zpx(6.))
            .overflow_hidden()
            .border_1()
            .border_color(t.edge);
        match image {
            Some(image) => {
                let open = path.to_string();
                let preview_id = format!("{id}#preview");
                tracked(
                    preview_id.clone(),
                    frame
                        .id(SharedString::from(preview_id))
                        .bg(t.panel)
                        .cursor_pointer()
                        .relative()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_lightbox(Rc::from([open.clone()]), 0, None, window, cx);
                        }))
                        .child(img(image).size_full().object_fit(ObjectFit::Contain))
                        .child(self.pin_probe(path, Tier::Preview, None, cx)),
                )
                .into_any_element()
            }
            None => {
                self.images.awaiting_view.set(true);
                frame
                    .relative()
                    .bg(t.panel.opacity(0.6))
                    .flex()
                    .items_center()
                    .justify_center()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child("Loading image…")
                    .child(self.view_probe(path.to_string(), Tier::Preview, None, cx))
                    .into_any_element()
            }
        }
    }

    fn image_placeholder(
        &self,
        id: &str,
        path: &str,
        failure: &Failure,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let retry = path.to_string();
        let chip = div()
            .id(SharedString::from(id.to_string()))
            .flex()
            .items_center()
            .gap(zpx(6.))
            .max_w(zpx(PREVIEW_MAX_W))
            .px(zpx(8.))
            .py(zpx(4.))
            .rounded(zpx(6.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .when(failure.retryable(), |chip| {
                chip.cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new("Try again").build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.retry_image(&retry, cx)))
            })
            .child(icon(Key::Image, Size::Xs).flex_shrink_0())
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_family(hyprlayer_ui::fonts::MONO)
                    .child(path.to_string()),
            )
            .child(div().flex_shrink_0().child(failure.label()));
        tracked(id.to_string(), chip).into_any_element()
    }

    pub(super) fn toggle_image(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.images.minimized.remove(key) {
            self.images.minimized.insert(key.to_string());
        }
        cx.notify();
    }

    fn retry_image(&mut self, path: &str, cx: &mut Context<Self>) {
        self.images.retries += 1;
        self.images.failed.retain(|(failed, _), _| failed != path);
        self.images.dims.remove(path);
        let session = self.session_key(cx);
        let path: Arc<str> = Arc::from(path);
        ImageCache::remove_where(cx, |key| key.session != session || key.path != path);
        cx.notify();
    }

    fn fetch(
        &self,
        path: String,
        fit: Option<ImageFit>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Result<Fetched, Failure>>> {
        let client = self.connection.read(cx).client()?;
        let session_id = self.model.read(cx).id().to_string();
        let read = self.io.spawn(async move {
            if !client.server_features().session_images {
                return Err(Failure::ServerTooOld);
            }
            // server-compat: gated on session_images
            failure_of(client.read_session_image(session_id, path, fit).await)
        });
        Some(cx.background_spawn(async move { read.await.unwrap_or(Err(Failure::Unavailable)) }))
    }

    pub(super) fn request_image(&mut self, path: String, tier: Tier, cx: &mut Context<Self>) {
        let key = self.image_key(&path, tier, cx);
        let owner = cx.entity_id();
        let busy = self.images.failed.contains_key(&(path.clone(), tier))
            || self.images.loading.contains(&(path.clone(), tier))
            || self.images.loading.len() >= MAX_FETCHES
            || ImageCache::contains(cx, &key)
            || !ImageCache::may_fetch(cx, &key, owner);
        if busy {
            return;
        }
        let fit = image_cache::fit(tier, key.scale_factor());
        let Some(fetch) = self.fetch(path.clone(), Some(fit), cx) else {
            return;
        };
        self.images.loading.insert((path.clone(), tier));
        cx.spawn(async move |this, cx| {
            let decoded = match fetch.await {
                Ok(bytes) => {
                    let key = key.clone();
                    cx.background_spawn(async move {
                        image_cache::decode(bytes, &key).await.map_err(|e| match e {
                            ScaleError::TooLarge => Failure::TooLarge(0),
                            ScaleError::Undecodable => Failure::Undecodable,
                        })
                    })
                    .await
                }
                Err(failure) => Err(failure),
            };
            let _ = this.update(cx, |this, cx| {
                this.images.loading.remove(&(path.clone(), tier));
                match decoded {
                    Ok(decoded) => {
                        this.images.dims.insert(
                            path,
                            Dims {
                                width: decoded.width,
                                height: decoded.height,
                            },
                        );
                        let wanted = tier != Tier::Full || this.images.lightbox.get().is_some();
                        if wanted {
                            let owner = cx.entity_id();
                            ImageCache::insert(cx, key, decoded.image, owner);
                        }
                    }
                    Err(failure) => {
                        this.images.failed.insert((path, tier), failure);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn resolved(&self, path: &str) -> PathBuf {
        let given = Path::new(path);
        match given.is_absolute() {
            true => given.to_path_buf(),
            false => Path::new(&self.cwd).join(given),
        }
    }

    fn open_image_externally(&mut self, path: &str, cx: &mut Context<Self>) {
        let remote = matches!(
            self.connection.read(cx).target(),
            hyprlayer_client::hosts::Target::Remote(_)
        );
        if !remote {
            effects::run(
                Effect::OpenPath {
                    path: self.resolved(path),
                    app: None,
                },
                cx,
            );
            return;
        }
        let Some(fetch) = self.fetch(path.to_string(), None, cx) else {
            return;
        };
        let name = file_name(path);
        cx.spawn(async move |_, cx| {
            let Ok(Fetched { bytes, .. }) = fetch.await else {
                return;
            };
            let copied = cx
                .background_spawn(async move { copy_to_temp(&name, &bytes) })
                .await;
            if let Some(path) = copied {
                cx.update(|cx| effects::run(Effect::OpenPath { path, app: None }, cx));
            }
        })
        .detach();
    }

    fn open_from_thumb(
        &mut self,
        id: &str,
        paths: Rc<[String]>,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = match self.images.opener.take() {
            Some((opener, handle)) if opener == id => handle,
            _ => cx.focus_handle().tab_index(0).tab_stop(true),
        };
        self.images.opener = Some((id.to_string(), handle.clone()));
        cx.notify();
        self.open_lightbox(paths, at, Some(handle), window, cx);
    }

    fn open_lightbox(
        &mut self,
        paths: Rc<[String]>,
        at: usize,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let this = cx.weak_entity();
        let count = paths.len();
        let place = self.images.lightbox.clone();
        place.set(Some((at.min(count - 1), count)));
        let focus = cx.focus_handle();
        let focus_pending = Rc::new(Cell::new(true));
        let step: Rc<Step> = {
            let place = place.clone();
            Rc::new(move |delta, window| {
                if let Some((at, count)) = place.get() {
                    let next = (at as isize + delta).clamp(0, count as isize - 1) as usize;
                    place.set(Some((next, count)));
                    window.refresh();
                }
            })
        };
        let session = self.session_key(cx);
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            if focus_pending.replace(false) {
                let focus = focus.clone();
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
            let t = tokens(cx);
            let shown = place.get();
            let at = shown.map_or(0, |(at, _)| at);
            let path = paths[at].clone();
            let (image, dims, failure) = lightbox_state(&this, &path, shown.is_some(), window, cx);
            let viewport = window.viewport_size();
            let max_w = f32::from(DialogSize::X4.width().to_pixels(window.rem_size())) - 48.;
            let max_h = (f32::from(viewport.height) * 0.75).max(120.);
            let (w, h) = dims.map_or((max_w, 200.), |d| fit(d.width, d.height, max_w, max_h));
            let picture = match (&image, &failure) {
                (Some(image), _) => img(image.clone())
                    .w(px(w))
                    .h(px(h))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                (None, failure) => div()
                    .w(px(w))
                    .h(px(h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(
                        failure
                            .as_ref()
                            .map_or_else(|| "Loading image…".into(), Failure::label),
                    )
                    .into_any_element(),
            };
            let size = dims.map_or_else(String::new, |d| format!(" · {}×{}", d.width, d.height));
            let counter = (count > 1).then(|| format!("{} of {count}", at + 1));
            let arrow = |id: &'static str, key: Key, delta: isize, enabled: bool| {
                let step = step.clone();
                tracked(
                    id,
                    div()
                        .id(id)
                        .flex_shrink_0()
                        .p(zpx(4.))
                        .rounded(zpx(6.))
                        .text_color(if enabled {
                            t.ink_dim
                        } else {
                            t.ink_dim.opacity(0.4)
                        })
                        .when(enabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.text_color(t.ink).bg(t.edge.opacity(0.6)))
                                .on_click(move |_, window, _| step(delta, window))
                        })
                        .child(icon(key, Size::Sm)),
                )
            };
            let stage = div()
                .flex()
                .items_center()
                .justify_center()
                .gap(zpx(8.))
                .when(count > 1, |el| {
                    el.child(arrow("image-lightbox-prev", Key::ChevronLeft, -1, at > 0))
                })
                .child(picture)
                .when(count > 1, |el| {
                    el.child(arrow(
                        "image-lightbox-next",
                        Key::ChevronRight,
                        1,
                        at + 1 < count,
                    ))
                });
            let keys = step.clone();
            let (external, open_path) = (this.clone(), path.clone());
            let closed = place.clone();
            let released = session.clone();
            let retried = this.clone();
            let restore = restore.clone();
            sized(dialog, DialogSize::X4, window)
                .title(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(zpx(8.))
                        .child(hyprlayer_ui::dialog::title(file_name(&path)))
                        .children(counter.map(|counter| {
                            div().typed(Type::Meta).text_color(t.ink_dim).child(counter)
                        })),
                )
                .on_close(move |_, window, cx| {
                    if let Some(handle) = restore.clone() {
                        window.defer(cx, move |window, cx| handle.focus(window, cx));
                    }
                    closed.set(None);
                    let _ = retried.update(cx, |this, _| {
                        this.images
                            .failed
                            .retain(|(_, tier), _| *tier != Tier::Full);
                    });
                    let session = released.clone();
                    ImageCache::remove_where(cx, |key| {
                        key.session != session || key.tier != Tier::Full
                    });
                })
                .child(tracked(
                    "image-lightbox",
                    div()
                        .id("image-lightbox")
                        .track_focus(&focus)
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            let delta = match event.keystroke.key.as_str() {
                                "left" => -1,
                                "right" => 1,
                                _ => return,
                            };
                            cx.stop_propagation();
                            keys(delta, window);
                        })
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(zpx(8.))
                        .child(stage)
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(zpx(8.))
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .child(format!("{path}{size}")),
                                )
                                .when(dims.is_some(), |el| {
                                    el.child(tracked(
                                        "image-lightbox-external",
                                        div()
                                            .id("image-lightbox-external")
                                            .flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(zpx(4.))
                                            .p(zpx(2.))
                                            .rounded(zpx(3.))
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.text_color(t.ink).bg(t.edge.opacity(0.6))
                                            })
                                            .on_click(move |_, _, cx| {
                                                let _ = external.update(cx, |this, cx| {
                                                    this.open_image_externally(&open_path, cx);
                                                });
                                            })
                                            .child(icon(Key::External, Size::Xs))
                                            .child("Open externally"),
                                    ))
                                }),
                        ),
                ))
        });
    }
}

fn lightbox_state(
    this: &WeakEntity<Transcript>,
    path: &str,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> (Option<Arc<RenderImage>>, Option<Dims>, Option<Failure>) {
    let Some(view) = this.upgrade() else {
        return (None, None, None);
    };
    let (key, dims, failure) = {
        let transcript = view.read(cx);
        (
            transcript.image_key(path, Tier::Full, cx),
            transcript.images.dims.get(path).copied(),
            transcript.images.failure(path, Tier::Full),
        )
    };
    let image = ImageCache::get(cx, &key, this.entity_id());
    if open && image.is_none() && failure.is_none() {
        let (this, path) = (this.clone(), path.to_string());
        window.defer(cx, move |_, cx| {
            let _ = this.update(cx, |this, cx| this.request_image(path, Tier::Full, cx));
        });
    }
    (image, dims, failure)
}

fn copy_to_temp(name: &str, bytes: &[u8]) -> Option<PathBuf> {
    use std::io::Write as _;
    let base = dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("hyprlayer-images");
    match private_dir(&base) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return None,
        _ => {}
    }
    let dir = base.join(uuid::Uuid::new_v4().to_string());
    private_dir(&dir).ok()?;
    if !ours(&base, &dir) {
        let _ = std::fs::remove_dir(&dir);
        return None;
    }
    prune_temp(&base);
    let dest = dir.join(temp_name(name));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .and_then(|mut file| file.write_all(bytes))
        .ok()
        .map(|_| dest)
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dir)
}

#[cfg(unix)]
fn ours(base: &Path, made: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (Ok(base), Ok(made)) = (std::fs::symlink_metadata(base), std::fs::metadata(made)) else {
        return false;
    };
    base.file_type().is_dir() && base.uid() == made.uid() && base.mode() & 0o022 == 0
}

#[cfg(not(unix))]
fn ours(base: &Path, _made: &Path) -> bool {
    std::fs::symlink_metadata(base).is_ok_and(|meta| meta.file_type().is_dir())
}

fn temp_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c.is_control() || r#"<>:"/\|?*"#.contains(c) {
            true => '_',
            false => c,
        })
        .collect();
    match safe.trim_start_matches('.').is_empty() || safe.starts_with('.') {
        true => format!("image{safe}"),
        false => safe,
    }
}

fn prune_temp(base: &Path) {
    let real_dir = std::fs::symlink_metadata(base).is_ok_and(|meta| meta.file_type().is_dir());
    if !real_dir {
        return;
    }
    let stale = std::time::SystemTime::now() - TEMP_LIFETIME;
    std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified < stale)
        })
        .for_each(|entry| {
            let _ = std::fs::remove_dir_all(entry.path());
        });
}
