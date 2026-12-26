use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Bounds, Context, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit, ParentElement as _, Pixels,
    RenderImage, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, WeakEntity, Window, canvas, div, img, linear_color_stop, linear_gradient, px,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::runtime::image_format::ImageFormat;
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
use super::image_cache::{
    self, Fetched, ImageCache, PREVIEW_MAX_H, PREVIEW_MAX_W, Picture, THUMB_H, Tier,
};
use crate::effects::{self, Effect};
use crate::navigation::toast::{self, Toast, Tone};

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

    fn is_answer(&self) -> bool {
        !matches!(self, Self::Unavailable | Self::ServerTooOld)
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
    dims: HashMap<Picture, Dims>,
    failed: HashMap<(Picture, Tier), Failure>,
    loading: HashSet<Picture>,
    stale: HashSet<Picture>,
    not_kept: HashSet<Picture>,
    mentions: HashSet<(String, Arc<str>)>,
    keeps_reads: bool,
    minimized: HashSet<String>,
    named_in_replies: HashSet<Arc<str>>,
    awaiting_view: Rc<Cell<bool>>,
    lightbox: Rc<Cell<Option<(usize, usize)>>>,
    opener: Option<(String, FocusHandle)>,
    strips: HashMap<String, ScrollHandle>,
    scale: u32,
    retries: u32,
    row_width: Rc<Cell<f32>>,
}

impl Images {
    fn failure(&self, picture: &Picture, tier: Tier) -> Option<Failure> {
        self.failed.get(&(picture.clone(), tier)).cloned()
    }

    fn card_failure(&self, picture: &Picture) -> Option<Failure> {
        self.failure(picture, Tier::Preview)
            .or_else(|| self.failure(picture, Tier::Thumb))
    }

    fn resolved(&self, picture: &Picture) -> Picture {
        match self.keeps_reads && !self.not_kept.contains(picture) {
            true => picture.clone(),
            false => Picture::file(&picture.path),
        }
    }

    fn mentioned(&mut self, owner: &str, picture: &Picture) -> Picture {
        let shown = self.resolved(picture);
        if shown.read.is_none() {
            let by = picture.read.as_deref().unwrap_or(owner).to_string();
            let new = self.mentions.insert((by, shown.path.clone()));
            if new && (self.dims.contains_key(&shown) || self.loading.contains(&shown)) {
                self.stale.insert(shown.clone());
            }
            if new {
                self.failed.retain(|(failed, _), _| *failed != shown);
            }
        }
        shown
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

    pub(super) fn begin_frame(&mut self, scale: f32, keeps_reads: Option<bool>) {
        self.keeps_reads = keeps_reads.unwrap_or(self.keeps_reads);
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
            .map(|picture| picture.path)
            .collect();
    }

    pub(super) fn of_tool(&self, tool: &Tool) -> Option<Picture> {
        read_image(tool).filter(|picture| !self.named_in_replies.contains(&picture.path))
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
        let mut pictures: Vec<&Picture> = self
            .dims
            .keys()
            .chain(self.failed.keys().map(|(picture, _)| picture))
            .chain(&self.loading)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        pictures.sort();
        json!(
            pictures
                .into_iter()
                .map(|picture| {
                    let full = self.failure(picture, Tier::Full);
                    let mut entry = match (
                        self.card_failure(picture).as_ref(),
                        self.dims.get(picture),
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
                    entry["path"] = json!(&*picture.path);
                    entry["read"] = json!(picture.read.as_deref());
                    entry["minimized"] = json!(self.minimized.contains(&*picture.path));
                    entry["cached"] = json!(ImageCache::tiers(cx, session, picture));
                    entry["colors"] = ImageCache::colors(cx, session, picture);
                    entry
                })
                .collect::<Vec<_>>()
        )
    }
}

pub(super) const BUBBLE_SHARE: f32 = 0.85;
const BUBBLE_INSET: f32 = 30.;

pub(super) fn in_text(text: &str) -> impl Iterator<Item = Picture> {
    image_paths::in_text(text)
        .into_iter()
        .map(|path| Picture::file(&path))
}

fn read_image(tool: &Tool) -> Option<Picture> {
    if tool.name != "Read" || tool.status != Status::Done {
        return None;
    }
    let input: Value = serde_json::from_str(&tool.input).ok()?;
    let path = input.get("file_path")?.as_str()?;
    image_paths::is_image_path(path).then(|| Picture::seen_by(&tool.tool_use_id, path))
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

    fn image_key(&self, picture: &Picture, tier: Tier, cx: &App) -> image_cache::Key {
        image_cache::Key {
            session: self.session_key(cx),
            picture: picture.clone(),
            tier,
            scale: self.images.scale.max(100),
        }
    }

    fn cached_image(
        &self,
        picture: &Picture,
        tier: Tier,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let key = self.image_key(picture, tier, cx);
        ImageCache::peek(cx, &key)
    }

    fn pin_probe(
        &self,
        picture: &Picture,
        tier: Tier,
        strip: Option<ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = self.image_key(picture, tier, cx);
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
        pictures: Vec<Picture>,
        under_tool: bool,
        thumbs: bool,
        fit_within: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut seen = HashSet::new();
        let pictures: Rc<[Picture]> = pictures
            .iter()
            .map(|picture| self.images.mentioned(owner, picture))
            .filter(|picture| seen.insert(picture.clone()))
            .collect();
        let body = match &*pictures {
            [] => return None,
            [picture] if !thumbs => self.image_card(owner, picture, fit_within, cx),
            _ => self.image_gallery(owner, &pictures, cx),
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
        pictures: &Rc<[Picture]>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("gallery:{owner}");
        let minimized = self.images.minimized.contains(&id);
        let header = (pictures.len() > 1).then(|| {
            div()
                .flex()
                .items_center()
                .h(zpx(18.))
                .max_w(zpx(PREVIEW_MAX_W))
                .typed(Type::Ui)
                .child(self.caption_toggle(
                    format!("{id}#toggle"),
                    id.clone(),
                    format!("{} images", pictures.len()),
                    cx,
                ))
        });
        let minimized = minimized && header.is_some();
        let strip = (!minimized).then(|| {
            let handle = self.images.strips.entry(id.clone()).or_default().clone();
            let thumbs: Vec<AnyElement> = pictures
                .iter()
                .enumerate()
                .map(|(at, picture)| self.image_thumb(owner, pictures, at, picture, &handle, cx))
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
        pictures: &Rc<[Picture]>,
        at: usize,
        picture: &Picture,
        strip: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let path = picture.path.clone();
        let read = (picture.read.as_deref()).map_or_else(String::new, |read| format!("@{read}"));
        let id = format!("image:{owner}:{path}{read}#thumb");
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
        let frame = match self.images.failure(picture, Tier::Thumb) {
            Some(failure) => {
                let retry = picture.clone();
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
                                    .child(file_name(&path)),
                            ),
                    )
                    .child(div().min_w_0().truncate().child(failure.label()))
            }
            None => {
                let dims = self.images.dims.get(picture).copied();
                let pictures = pictures.clone();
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
                            Some(d) => format!("{} · {}×{}", file_name(&path), d.width, d.height),
                            None => file_name(&path),
                        };
                        move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                    })
                    .on_key_down(cx.listener({
                        let (pictures, id) = (pictures.clone(), id.clone());
                        move |this, event: &KeyDownEvent, window, cx| {
                            let activates =
                                matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    && !event.keystroke.modifiers.modified();
                            if activates {
                                cx.stop_propagation();
                                this.open_from_thumb(&id, pictures.clone(), at, window, cx);
                            }
                        }
                    }))
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |this, _, window, cx| {
                            this.open_from_thumb(&id, pictures.clone(), at, window, cx);
                        }
                    }));
                match self.cached_image(picture, Tier::Thumb, cx) {
                    Some(image) => frame
                        .child(img(image).size_full().object_fit(ObjectFit::Cover))
                        .child(self.pin_probe(picture, Tier::Thumb, Some(strip.clone()), cx)),
                    None => frame,
                }
                .children(self.view_probe(
                    picture,
                    Tier::Thumb,
                    Some(strip.clone()),
                    cx,
                ))
            }
        };
        tracked(id, frame).into_any_element()
    }

    fn view_probe(
        &self,
        picture: &Picture,
        tier: Tier,
        strip: Option<ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.image_key(picture, tier, cx);
        if ImageCache::contains(cx, &key) && !self.images.stale.contains(picture) {
            return None;
        }
        self.images.awaiting_view.set(true);
        let picture = picture.clone();
        let this = cx.weak_entity();
        let scroll = self.scroll.clone();
        let probe = canvas(
            move |bounds, _, cx| {
                if near(
                    bounds,
                    scroll.bounds(),
                    strip.as_ref().map(ScrollHandle::bounds),
                ) {
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |this, cx| this.request_image(picture, tier, cx));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        Some(probe.into_any_element())
    }

    fn image_card(
        &mut self,
        owner: &str,
        picture: &Picture,
        fit_within: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = picture.path.clone();
        let id = format!("image:{owner}:{path}");
        if let Some(failure) = self.images.failure(picture, Tier::Preview) {
            return self.image_placeholder(&id, picture, &failure, cx);
        }
        let minimized = self.images.minimized.contains(&*path);
        let body = (!minimized).then(|| self.image_preview(&id, picture, fit_within, cx));
        let t = tokens(cx);
        let toggle = self.caption_toggle(
            format!("{id}#toggle"),
            path.to_string(),
            file_name(&path),
            cx,
        );
        let opened = picture.clone();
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
                this.open_image_externally(&opened, cx);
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
            .when(self.images.dims.contains_key(picture), |el| {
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
        picture: &Picture,
        fit_within: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let dims = self.images.dims.get(picture).copied();
        let image = self.cached_image(picture, Tier::Preview, cx);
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
                let open = picture.clone();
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
                        .child(self.pin_probe(picture, Tier::Preview, None, cx))
                        .children(self.view_probe(picture, Tier::Preview, None, cx)),
                )
                .into_any_element()
            }
            None => frame
                .relative()
                .bg(t.panel.opacity(0.6))
                .flex()
                .items_center()
                .justify_center()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child("Loading image…")
                .children(self.view_probe(picture, Tier::Preview, None, cx))
                .into_any_element(),
        }
    }

    fn image_placeholder(
        &self,
        id: &str,
        picture: &Picture,
        failure: &Failure,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let retry = picture.clone();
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
                    .child(picture.path.to_string()),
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

    fn retry_image(&mut self, picture: &Picture, cx: &mut Context<Self>) {
        self.images.retries += 1;
        self.images
            .failed
            .retain(|(failed, _), _| failed != picture);
        self.images.dims.remove(picture);
        self.images
            .not_kept
            .retain(|not_kept| not_kept.path != picture.path);
        let session = self.session_key(cx);
        ImageCache::remove_where(cx, |key| key.session != session || key.picture != *picture);
        cx.notify();
    }

    fn fetch(
        &self,
        picture: &Picture,
        fit: Option<ImageFit>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<Result<Fetched, Failure>>> {
        let client = self.connection.read(cx).client()?;
        let session_id = self.model.read(cx).id().to_string();
        let Picture { path, read } = picture.clone();
        let answer = self.io.spawn(async move {
            let features = client.server_features();
            failure_of(match read {
                Some(_) if !features.tool_images => return Err(Failure::ServerTooOld),
                None if !features.session_images => return Err(Failure::ServerTooOld),
                Some(read) => {
                    let path = Some(path.to_string());
                    // server-compat: gated on tool_images
                    let answer = client.read_tool_image(session_id, read.to_string(), path, fit);
                    answer.await
                }
                None => {
                    // server-compat: gated on session_images
                    let answer = client.read_session_image(session_id, path.to_string(), fit);
                    answer.await
                }
            })
        });
        Some(cx.background_spawn(async move { answer.await.unwrap_or(Err(Failure::Unavailable)) }))
    }

    pub(super) fn request_image(&mut self, picture: Picture, tier: Tier, cx: &mut Context<Self>) {
        let key = self.image_key(&picture, tier, cx);
        let owner = cx.entity_id();
        let current = ImageCache::contains(cx, &key) && !self.images.stale.contains(&picture);
        let busy = self.images.failed.contains_key(&(picture.clone(), tier))
            || self.images.loading.contains(&picture)
            || self.images.loading.len() >= MAX_FETCHES
            || current
            || !ImageCache::may_fetch(cx, &key, owner);
        if busy {
            return;
        }
        // WHY: the file may have changed since, so every size held is made again from this one read.
        let keys: Vec<image_cache::Key> = Tier::ALL
            .into_iter()
            .filter_map(|held| {
                let key = self.image_key(&picture, held, cx);
                (held == tier || ImageCache::contains(cx, &key)).then_some(key)
            })
            .collect();
        let widest = keys.last().map_or(tier, |key| key.tier);
        let fit = image_cache::fit(widest, key.scale_factor());
        let Some(fetch) = self.fetch(&picture, Some(fit), cx) else {
            return;
        };
        self.images.stale.remove(&picture);
        self.images.loading.insert(picture.clone());
        cx.spawn(async move |this, cx| {
            let decoded = match fetch.await {
                Ok(fetched) => cx.background_spawn(decode_all(fetched, keys)).await,
                Err(failure) => Err(failure),
            };
            let _ = this.update(cx, |this, cx| {
                this.images.loading.remove(&picture);
                match decoded {
                    Ok((dims, images)) => {
                        this.images.dims.insert(picture, dims);
                        let opened = this.images.lightbox.get().is_some();
                        let owner = cx.entity_id();
                        images
                            .into_iter()
                            .filter(|(key, _)| key.tier != Tier::Full || opened)
                            .for_each(|(key, image)| ImageCache::insert(cx, key, image, owner));
                    }
                    Err(failure) if picture.read.is_some() && failure.is_answer() => {
                        this.images.not_kept.insert(picture);
                    }
                    Err(_) if ImageCache::contains(cx, &key) => {}
                    Err(failure) => {
                        this.images.failed.insert((picture, tier), failure);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_image(&mut self, picture: &Picture, cx: &mut Context<Self>) {
        if picture.read.is_none() {
            self.images.stale.insert(picture.clone());
            cx.notify();
        }
    }

    fn resolved(&self, path: &str) -> PathBuf {
        let given = Path::new(path);
        match given.is_absolute() {
            true => given.to_path_buf(),
            false => Path::new(&self.cwd).join(given),
        }
    }

    fn read_at(&self, picture: &Picture, cx: &App) -> Option<f64> {
        let entry = self.model.read(cx).entry()?;
        entry.view.call_times.get(&**picture.read.as_ref()?)?.closed
    }

    fn open_image_externally(&mut self, picture: &Picture, cx: &mut Context<Self>) {
        let picture = self.images.resolved(picture);
        let remote = matches!(
            self.connection.read(cx).target(),
            hyprlayer_client::hosts::Target::Remote(_)
        );
        let file = (!remote).then(|| self.resolved(&picture.path));
        let read_at = self.read_at(&picture, cx);
        self.refresh_image(&picture, cx);
        cx.spawn(async move |this, cx| {
            let looked = file.clone();
            let as_read = cx
                .background_spawn(async move { looked.filter(|file| unchanged(file, read_at)) })
                .await;
            let opened = match as_read {
                Some(file) => Ok(file),
                None => Self::copy_of(&this, &picture, remote, cx)
                    .await
                    .or_else(|failure| file.filter(|file| file.is_file()).ok_or(failure)),
            };
            cx.update(|cx| match opened {
                Ok(path) => effects::run(Effect::OpenPath { path, app: None }, cx),
                Err(failure) => {
                    let toast = Toast::new("Couldn't open the image", Tone::Bad);
                    toast::show(toast.body(failure.label()), cx);
                }
            });
        })
        .detach();
    }

    async fn copy_of(
        this: &WeakEntity<Self>,
        picture: &Picture,
        remote: bool,
        cx: &mut AsyncApp,
    ) -> Result<PathBuf, Failure> {
        let fetched = match Self::fetched(this, picture, cx).await {
            Err(failure) if picture.read.is_some() && failure.is_answer() => {
                let _ = this.update(cx, |this, cx| {
                    this.images.not_kept.insert(picture.clone());
                    cx.notify();
                });
                match remote {
                    true => Self::fetched(this, &Picture::file(&picture.path), cx).await,
                    false => Err(failure),
                }
            }
            fetched => fetched,
        }?;
        let name = named_as(&file_name(&picture.path), &fetched.bytes);
        cx.background_spawn(async move { copy_to_temp(&name, &fetched.bytes) })
            .await
            .ok_or(Failure::Unavailable)
    }

    async fn fetched(
        this: &WeakEntity<Self>,
        picture: &Picture,
        cx: &mut AsyncApp,
    ) -> Result<Fetched, Failure> {
        match this.update(cx, |this, cx| this.fetch(picture, None, cx)) {
            Ok(Some(fetch)) => fetch.await,
            _ => Err(Failure::Unavailable),
        }
    }

    fn open_from_thumb(
        &mut self,
        id: &str,
        pictures: Rc<[Picture]>,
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
        self.open_lightbox(pictures, at, Some(handle), window, cx);
    }

    fn open_lightbox(
        &mut self,
        pictures: Rc<[Picture]>,
        at: usize,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if pictures.is_empty() {
            return;
        }
        let this = cx.weak_entity();
        let count = pictures.len();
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
            let picture = pictures[at].clone();
            let path = picture.path.clone();
            let (image, dims, failure) =
                lightbox_state(&this, &picture, shown.is_some(), window, cx);
            let viewport = window.viewport_size();
            let max_w = f32::from(DialogSize::X4.width().to_pixels(window.rem_size())) - 48.;
            let max_h = (f32::from(viewport.height) * 0.75).max(120.);
            let (w, h) = dims.map_or((max_w, 200.), |d| fit(d.width, d.height, max_w, max_h));
            let painted = match (&image, &failure) {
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
                .child(painted)
                .when(count > 1, |el| {
                    el.child(arrow(
                        "image-lightbox-next",
                        Key::ChevronRight,
                        1,
                        at + 1 < count,
                    ))
                });
            let keys = step.clone();
            let (external, opened) = (this.clone(), picture.clone());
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
                                                    this.open_image_externally(&opened, cx);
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
    picture: &Picture,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> (Option<Arc<RenderImage>>, Option<Dims>, Option<Failure>) {
    let Some(view) = this.upgrade() else {
        return (None, None, None);
    };
    let (picture, key, dims, failure) = {
        let transcript = view.read(cx);
        let picture = transcript.images.resolved(picture);
        (
            picture.clone(),
            transcript.image_key(&picture, Tier::Full, cx),
            transcript.images.dims.get(&picture).copied(),
            transcript.images.failure(&picture, Tier::Full),
        )
    };
    let image = ImageCache::get(cx, &key, this.entity_id());
    let stale = view.read(cx).images.stale.contains(&picture);
    if open && (image.is_none() || stale) && failure.is_none() {
        let this = this.clone();
        window.defer(cx, move |_, cx| {
            let _ = this.update(cx, |this, cx| this.request_image(picture, Tier::Full, cx));
        });
    }
    (image, dims, failure)
}

async fn decode_all(
    fetched: Fetched,
    keys: Vec<image_cache::Key>,
) -> Result<(Dims, Vec<(image_cache::Key, Arc<RenderImage>)>), Failure> {
    let mut images = Vec::with_capacity(keys.len());
    for key in keys {
        let image = image_cache::decode(&fetched, &key)
            .await
            .map_err(|e| match e {
                ScaleError::TooLarge => Failure::TooLarge(0),
                ScaleError::Undecodable => Failure::Undecodable,
            })?;
        images.push((key, image));
    }
    let dims = Dims {
        width: fetched.width,
        height: fetched.height,
    };
    Ok((dims, images))
}

fn unchanged(file: &Path, read_at: Option<f64>) -> bool {
    let Ok(meta) = std::fs::metadata(file) else {
        return false;
    };
    let modified = (meta.modified().ok())
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|at| at.as_secs_f64() * 1000.);
    meta.is_file() && !(read_at.zip(modified)).is_some_and(|(read, modified)| modified > read)
}

fn named_as(name: &str, bytes: &[u8]) -> String {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let ext = ext.to_ascii_lowercase();
    match ImageFormat::sniff(bytes).map(ImageFormat::ext) {
        Some(real) if real != ext.replace("jpeg", "jpg") => format!("{stem}.{real}"),
        _ => name.to_string(),
    }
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
