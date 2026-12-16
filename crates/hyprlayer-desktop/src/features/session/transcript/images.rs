use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Image, ImageFormat, InteractiveElement as _,
    IntoElement, KeyDownEvent, ObjectFit, ParentElement as _, Pixels, RenderImage, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, canvas,
    div, img, linear_color_stop, linear_gradient, px,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::runtime::image_format::ImageFormat as WireFormat;
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::SessionImage;
use hyprlayer_ui::dialog::{Size as DialogSize, sized};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use image::imageops::{self, FilterType};
use image::{Frame, ImageReader};
use serde_json::{Value, json};

use super::super::rows::{Body, Row, Status, Tool};
use super::Transcript;
use crate::effects::{self, Effect};

const PREVIEW_MAX_W: f32 = 560.;
const PREVIEW_MAX_H: f32 = 320.;
const THUMB_H: f32 = 96.;
const PREVIEW_LONGEST_EDGE: u32 = 1600;
const MAX_PIXELS: u64 = 40_000_000;
const EXTENSIONS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];
const TOKEN_EDGES: &[char] = &['`', '\'', '"', '(', ')', '<', '>', '[', ']', '*', '{', '}'];

type Step = dyn Fn(isize, &mut Window);

#[derive(Clone)]
pub(super) struct Shown {
    full: Arc<Image>,
    preview: Arc<RenderImage>,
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
    fn label(&self) -> String {
        match self {
            Self::Missing => "File not found".into(),
            Self::TooLarge(0) => "Too large to show".into(),
            Self::TooLarge(bytes) => format!("Too large to show ({:.1} MB)", *bytes as f64 / 1e6),
            Self::Unsupported => "Not a PNG, JPEG, GIF or WebP image".into(),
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

#[derive(Clone)]
pub(super) enum Shot {
    Loading,
    Shown(Shown),
    Failed(Failure),
}

#[derive(Default)]
pub(super) struct Images {
    shots: HashMap<String, Shot>,
    minimized: HashSet<String>,
    named_in_replies: HashSet<String>,
    awaiting_view: Rc<Cell<bool>>,
    lightbox: Rc<Cell<Option<(usize, usize)>>>,
    strips: HashMap<String, ScrollHandle>,
}

impl Images {
    pub(super) fn awaiting_view(&self) -> bool {
        self.awaiting_view.get()
    }

    pub(super) fn begin_frame(&self) {
        self.awaiting_view.set(false);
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

    pub(super) fn dump(&self) -> Value {
        let mut paths: Vec<&String> = self.shots.keys().collect();
        paths.sort();
        json!(
            paths
                .into_iter()
                .map(|path| {
                    let state = match &self.shots[path] {
                        Shot::Loading => json!({ "state": "loading" }),
                        Shot::Shown(s) => json!({
                            "state": "shown",
                            "width": s.width,
                            "height": s.height,
                        }),
                        Shot::Failed(f) => json!({ "state": "failed", "reason": f.key() }),
                    };
                    let mut entry = state;
                    entry["path"] = json!(path);
                    entry["minimized"] = json!(self.minimized.contains(path));
                    entry
                })
                .collect::<Vec<_>>()
        )
    }
}

fn is_image_path(path: &str) -> bool {
    EXTENSIONS.iter().any(|ext| {
        path.len() >= ext.len()
            && path
                .get(path.len() - ext.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(ext))
    })
}

fn names_an_image(text: &str) -> bool {
    text.match_indices('.').any(|(at, _)| {
        EXTENSIONS.iter().any(|ext| {
            text.get(at..at + ext.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(ext))
        })
    })
}

fn is_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

fn without_file_scheme(target: &str) -> &str {
    target.strip_prefix("file://").unwrap_or(target)
}

fn markdown_targets(text: &str) -> impl Iterator<Item = String> + '_ {
    text.match_indices("![").filter_map(move |(at, _)| {
        let rest = &text[at + 2..];
        let close = rest.find("](")?;
        let target = rest[close + 2..].split(')').next()?.trim();
        let target = target.split_whitespace().next()?;
        let target = target.trim_start_matches('<').trim_end_matches('>');
        let target = without_file_scheme(target);
        let remote = target.contains("://") || target.starts_with("data:");
        (!remote && is_image_path(target)).then(|| target.to_string())
    })
}

fn bare_paths(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| c.is_whitespace() || TOKEN_EDGES.contains(&c))
        .map(|token| without_file_scheme(token).trim_end_matches(['.', ',', ':', ';', '!', '?']))
        .filter(|token| is_absolute(token) && is_image_path(token))
        .map(str::to_string)
}

pub(super) fn in_text(text: &str) -> Vec<String> {
    if !names_an_image(text) {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    markdown_targets(text)
        .chain(bare_paths(text))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

fn read_image(tool: &Tool) -> Option<String> {
    if tool.name != "Read" || tool.status != Status::Done {
        return None;
    }
    let input: Value = serde_json::from_str(&tool.input).ok()?;
    let path = input.get("file_path")?.as_str()?;
    is_image_path(path).then(|| path.to_string())
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn gpui_format(format: WireFormat) -> ImageFormat {
    match format {
        WireFormat::Png => ImageFormat::Png,
        WireFormat::Jpeg => ImageFormat::Jpeg,
        WireFormat::Gif => ImageFormat::Gif,
        WireFormat::Webp => ImageFormat::Webp,
    }
}

fn decode(format: WireFormat, bytes: Vec<u8>) -> Result<Shown, Failure> {
    let reader = || {
        ImageReader::new(std::io::Cursor::new(bytes.as_slice()))
            .with_guessed_format()
            .map_err(|_| Failure::Undecodable)
    };
    let (width, height) = reader()?
        .into_dimensions()
        .map_err(|_| Failure::Undecodable)?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(Failure::TooLarge(0));
    }
    let decoded = reader()?
        .decode()
        .map_err(|_| Failure::Undecodable)?
        .into_rgba8();
    let longest = width.max(height).max(1);
    let mut preview = match longest > PREVIEW_LONGEST_EDGE {
        true => {
            let scale = PREVIEW_LONGEST_EDGE as f32 / longest as f32;
            let w = ((width as f32 * scale).round() as u32).max(1);
            let h = ((height as f32 * scale).round() as u32).max(1);
            imageops::resize(&decoded, w, h, FilterType::Triangle)
        }
        false => decoded,
    };
    // gpui's sprite atlas takes BGRA.
    for pixel in preview.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Shown {
        full: Arc::new(Image::from_bytes(gpui_format(format), bytes)),
        preview: Arc::new(RenderImage::new(vec![Frame::new(preview)])),
        width,
        height,
    })
}

fn fit(width: u32, height: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (max_w / w).min(max_h / h).min(1.);
    (w * scale, h * scale)
}

fn near_view(bounds: Bounds<Pixels>, view: Bounds<Pixels>) -> bool {
    let margin = view.size.height;
    bounds.bottom() > view.top() - margin && bounds.top() < view.bottom() + margin
}

impl Transcript {
    pub(super) fn image_cards(
        &mut self,
        owner: &str,
        paths: &[String],
        under_tool: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let body = match paths {
            [] => return None,
            [path] => self.image_card(owner, path, cx),
            _ => self.image_gallery(owner, paths, cx),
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
        paths: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("gallery:{owner}");
        let minimized = self.images.minimized.contains(&id);
        let header = div()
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
            ));
        let strip = (!minimized).then(|| {
            let thumbs: Vec<AnyElement> = paths
                .iter()
                .enumerate()
                .map(|(at, path)| self.image_thumb(owner, paths, at, path, cx))
                .collect();
            let handle = self.images.strips.entry(id.clone()).or_default().clone();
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
            .child(header)
            .children(strip);
        tracked(id, card).into_any_element()
    }

    fn image_thumb(
        &mut self,
        owner: &str,
        paths: &[String],
        at: usize,
        path: &str,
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
        let frame = match self.images.shots.get(path).cloned() {
            Some(Shot::Shown(shown)) => {
                let ratio = shown.width as f32 / shown.height.max(1) as f32;
                let paths = paths.to_vec();
                frame
                    .w(zpx((THUMB_H * ratio).clamp(THUMB_H / 2., PREVIEW_MAX_W)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_lightbox(paths.clone(), at, window, cx);
                    }))
                    .child(
                        img(shown.preview.clone())
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    )
            }
            Some(Shot::Failed(failure)) => frame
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
                .child(div().min_w_0().truncate().child(failure.label())),
            loading => frame
                .w(zpx(THUMB_H))
                .relative()
                .children(loading.is_none().then(|| {
                    self.images.awaiting_view.set(true);
                    self.view_probe(path.to_string(), cx)
                })),
        };
        tracked(id, frame).into_any_element()
    }

    fn view_probe(&self, path: String, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let scroll = self.scroll.clone();
        canvas(
            move |bounds, _, cx| {
                if near_view(bounds, scroll.bounds()) {
                    cx.defer(move |cx| {
                        let _ = this.update(cx, |this, cx| this.load_image(path, cx));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    fn image_card(&mut self, owner: &str, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let id = format!("image:{owner}:{path}");
        let minimized = self.images.minimized.contains(path);
        let body = match self.images.shots.get(path).cloned() {
            Some(Shot::Failed(failure)) => {
                return self.image_placeholder(&id, path, &failure, cx);
            }
            _ if minimized => None,
            Some(Shot::Shown(shown)) => Some(self.image_preview(&id, path, shown, cx)),
            Some(Shot::Loading) => Some(self.image_loading(None, cx)),
            None => {
                self.images.awaiting_view.set(true);
                Some(self.image_loading(Some(path.to_string()), cx))
            }
        };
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
            .when(
                matches!(self.images.shots.get(path), Some(Shot::Shown(_))),
                |el| el.child(tracked(external_id, external)),
            );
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
        &self,
        id: &str,
        path: &str,
        shown: Shown,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let (w, h) = fit(shown.width, shown.height, PREVIEW_MAX_W, PREVIEW_MAX_H);
        let path = path.to_string();
        let frame = div()
            .id(SharedString::from(format!("{id}#preview")))
            .flex_none()
            .w(zpx(w))
            .max_w_full()
            .aspect_ratio(w / h)
            .rounded(zpx(6.))
            .overflow_hidden()
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_lightbox(vec![path.clone()], 0, window, cx);
            }))
            .child(
                img(shown.preview.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            );
        tracked(format!("{id}#preview"), frame).into_any_element()
    }

    fn image_loading(&self, request: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let probe = request.map(|path| self.view_probe(path, cx));
        div()
            .relative()
            .w(zpx(PREVIEW_MAX_W))
            .max_w_full()
            .h(zpx(96.))
            .rounded(zpx(6.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel.opacity(0.6))
            .flex()
            .items_center()
            .justify_center()
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child("Loading image…")
            .children(probe)
            .into_any_element()
    }

    fn image_placeholder(&self, id: &str, path: &str, failure: &Failure, cx: &App) -> AnyElement {
        let t = tokens(cx);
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

    pub(super) fn toggle_image(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.images.minimized.remove(path) {
            self.images.minimized.insert(path.to_string());
        }
        cx.notify();
    }

    pub(super) fn load_image(&mut self, path: String, cx: &mut Context<Self>) {
        if self.images.shots.contains_key(&path) {
            return;
        }
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        self.images.shots.insert(path.clone(), Shot::Loading);
        cx.notify();
        if !client.server_features().session_images {
            self.images
                .shots
                .insert(path, Shot::Failed(Failure::ServerTooOld));
            return;
        }
        let session_id = self.model.read(cx).id().to_string();
        let wanted = path.clone();
        let read = self.io.spawn(async move {
            // server-compat: gated on session_images
            client.read_session_image(session_id, wanted).await
        });
        cx.spawn(async move |this, cx| {
            let answer = read
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let shot = match answer {
                Ok(SessionImage::Found { format, data }) => {
                    let decoded = cx
                        .background_spawn(async move {
                            B64.decode(data.as_bytes())
                                .map_err(|_| Failure::Undecodable)
                                .and_then(|bytes| decode(format, bytes))
                        })
                        .await;
                    decoded.map_or_else(Shot::Failed, Shot::Shown)
                }
                Ok(SessionImage::Missing) => Shot::Failed(Failure::Missing),
                Ok(SessionImage::TooLarge { bytes }) => Shot::Failed(Failure::TooLarge(bytes)),
                Ok(SessionImage::Unsupported) => Shot::Failed(Failure::Unsupported),
                Ok(SessionImage::Unreferenced) => Shot::Failed(Failure::Unreferenced),
                Err(_) => Shot::Failed(Failure::Unavailable),
            };
            let _ = this.update(cx, |this, cx| {
                this.images.shots.insert(path, shot);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_image_externally(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(Shot::Shown(shown)) = self.images.shots.get(path) else {
            return;
        };
        let local = !matches!(
            self.connection.read(cx).target(),
            hyprlayer_client::hosts::Target::Remote(_)
        );
        let target = match local {
            true => Some(PathBuf::from(path)),
            false => copy_to_temp(path, &shown.full.bytes),
        };
        if let Some(path) = target {
            effects::run(Effect::OpenPath { path, app: None }, cx);
        }
    }

    fn open_lightbox(
        &mut self,
        paths: Vec<String>,
        at: usize,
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
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            if focus_pending.replace(false) {
                let focus = focus.clone();
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
            let t = tokens(cx);
            let at = place.get().map_or(0, |(at, _)| at);
            let path = paths[at].clone();
            let shot = this
                .upgrade()
                .and_then(|view| view.read(cx).images.shots.get(&path).cloned());
            if shot.is_none() {
                let (this, path) = (this.clone(), path.clone());
                window.defer(cx, move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.load_image(path, cx));
                });
            }
            let viewport = window.viewport_size();
            let max_w = f32::from(DialogSize::X4.width().to_pixels(window.rem_size())) - 48.;
            let max_h = (f32::from(viewport.height) * 0.75).max(120.);
            let picture = match &shot {
                Some(Shot::Shown(shown)) => {
                    let (w, h) = fit(shown.width, shown.height, max_w, max_h);
                    img(shown.full.clone())
                        .w(px(w))
                        .h(px(h))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                }
                other => div()
                    .w(px(max_w))
                    .h(zpx(200.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(match other {
                        Some(Shot::Failed(failure)) => failure.label(),
                        _ => "Loading image…".into(),
                    })
                    .into_any_element(),
            };
            let size = match &shot {
                Some(Shot::Shown(shown)) => format!(" · {}×{}", shown.width, shown.height),
                _ => String::new(),
            };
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
                .on_close(move |_, _, _| closed.set(None))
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
                                .when(matches!(shot, Some(Shot::Shown(_))), |el| {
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

fn copy_to_temp(path: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("hyprlayer-images");
    std::fs::create_dir_all(&dir).ok()?;
    let digest = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    let dest = dir.join(format!("{digest:016x}-{}", file_name(path)));
    (dest.exists() || std::fs::write(&dest, bytes).is_ok()).then_some(dest)
}
