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
    IntoElement, ObjectFit, ParentElement as _, Pixels, RenderImage, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, canvas, div, img, px,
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
const PREVIEW_LONGEST_EDGE: u32 = 1600;
const MAX_PIXELS: u64 = 40_000_000;
const EXTENSIONS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];
const TOKEN_EDGES: &[char] = &['`', '\'', '"', '(', ')', '<', '>', '[', ']', '*', '{', '}'];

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
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        (!paths.is_empty()).then(|| {
            div()
                .mt(zpx(8.))
                .flex()
                .flex_col()
                .gap(zpx(8.))
                .children(paths.iter().map(|path| self.image_card(owner, path, cx)))
                .into_any_element()
        })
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
        let toggle_path = path.to_string();
        let toggle_id = format!("{id}#toggle");
        let toggle = div()
            .id(SharedString::from(toggle_id.clone()))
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
                this.toggle_image(&toggle_path, cx);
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
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(t.ink)
                    .child(file_name(path)),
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
            .gap(zpx(6.))
            .max_w(zpx(PREVIEW_MAX_W))
            .typed(Type::Ui)
            .child(tracked(toggle_id, toggle))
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
            .h(zpx(h))
            .max_w_full()
            .rounded(zpx(6.))
            .overflow_hidden()
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_lightbox(&path, window, cx);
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
        let probe = request.map(|path| {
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
        });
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

    fn open_lightbox(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Shot::Shown(shown)) = self.images.shots.get(path).cloned() else {
            return;
        };
        let this = cx.weak_entity();
        let path = path.to_string();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let viewport = window.viewport_size();
            let max_w = f32::from(DialogSize::X4.width().to_pixels(window.rem_size())) - 48.;
            let max_h = (f32::from(viewport.height) * 0.75).max(120.);
            let (w, h) = fit(shown.width, shown.height, max_w, max_h);
            let (this, open_path) = (this.clone(), path.clone());
            sized(dialog, DialogSize::X4, window)
                .title(hyprlayer_ui::dialog::title(file_name(&path)))
                .child(tracked(
                    "image-lightbox",
                    div()
                        .id("image-lightbox")
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(zpx(8.))
                        .child(
                            img(shown.full.clone())
                                .w(px(w))
                                .h(px(h))
                                .object_fit(ObjectFit::Contain),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(zpx(8.))
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(
                                    div().min_w_0().flex_1().truncate().child(format!(
                                        "{} · {}×{}",
                                        path, shown.width, shown.height
                                    )),
                                )
                                .child(tracked(
                                    "image-lightbox-external",
                                    div()
                                        .id("image-lightbox-external")
                                        .flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(zpx(4.))
                                        .cursor_pointer()
                                        .hover(move |s| s.text_color(t.ink))
                                        .on_click(move |_, _, cx| {
                                            let _ = this.update(cx, |this, cx| {
                                                this.open_image_externally(&open_path, cx);
                                            });
                                        })
                                        .child(icon(Key::External, Size::Xs))
                                        .child("Open externally"),
                                )),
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
