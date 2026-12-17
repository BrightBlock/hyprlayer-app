use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use gpui::{
    AppContext as _, ClipboardEntry, ClipboardItem, Context, Image, ImageFormat, PathPromptOptions,
    RenderImage,
};
use hyprlayer_client::hosts::Target;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind};
use hyprlayer_core::runtime::image_scale::TRANSFER_MEMORY_MB;
use hyprlayer_proto::WireError;

use super::super::tools::base_name;
use super::super::transcript::image_cache::{self, Fetched, ImageCache};
use super::Composer;
use super::menus::Popup;

const CLIPBOARD_IMAGE: &str = "pasted-image.png";
const THUMB_SOURCE_MAX: u64 = (TRANSFER_MEMORY_MB as u64) << 20;
#[derive(Clone)]
enum ThumbSource {
    Local(PathBuf),
    Pasted(Arc<Vec<u8>>),
}

pub(super) struct TrayThumbs {
    scale: u32,
    sources: HashMap<String, ThumbSource>,
    pending: HashSet<String>,
    failed: HashSet<String>,
}

impl Default for TrayThumbs {
    fn default() -> Self {
        Self {
            scale: 100,
            sources: HashMap::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
        }
    }
}

impl Composer {
    /// The paste hook: images and copied files attach; text falls through to the input.
    pub fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let images: Vec<Image> = (item.entries().iter())
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image.clone()),
                _ => None,
            })
            .collect();
        let paths: Vec<PathBuf> = (item.entries().iter())
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(p) => Some(p.paths()),
                _ => None,
            })
            .flatten()
            .cloned()
            .collect();
        if !images.is_empty() {
            for image in images {
                self.save_image(image, cx);
            }
            return true;
        }
        if !paths.is_empty() {
            self.import(paths, cx);
            return true;
        }
        false
    }

    /// PNG bytes go as they are; any other format is decoded and re-encoded as PNG.
    fn save_image(&mut self, image: Image, cx: &mut Context<Self>) {
        let svg = cx.svg_renderer();
        let png = cx
            .background_executor()
            .spawn(async move { png_bytes(&image, svg) });
        let id = self.workstream.id.clone();
        let (io, connection) = (self.io.clone(), self.connection.clone());
        cx.spawn(async move |this, cx| {
            let Some(png) = png.await else {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(crate::error::UiError::local(
                        "The clipboard image couldn't be read.",
                    ));
                    cx.notify();
                });
                return;
            };
            let Some(client) = cx.update(|cx| connection.read(cx).client()) else {
                return;
            };
            let data = base64::engine::general_purpose::STANDARD.encode(&png);
            let saved = io
                .spawn(async move {
                    client
                        .save_attachment(id, CLIPBOARD_IMAGE.into(), data)
                        .await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match saved {
                    Ok(Ok(path)) => {
                        this.load_thumb(path.clone(), Arc::new(png), cx);
                        this.attachments.push(Attachment {
                            path,
                            name: CLIPBOARD_IMAGE.into(),
                            kind: AttachmentKind::Image,
                        })
                    }
                    Ok(Err(e)) => this.error = Some(crate::error::UiError::from(e)),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_thumb(&mut self, stored: String, bytes: Arc<Vec<u8>>, cx: &mut Context<Self>) {
        self.tray
            .sources
            .insert(stored.clone(), ThumbSource::Pasted(bytes));
        self.reload_thumb(stored, cx);
    }

    fn load_thumb_from(&mut self, local: PathBuf, stored: String, cx: &mut Context<Self>) {
        self.tray
            .sources
            .insert(stored.clone(), ThumbSource::Local(local));
        self.reload_thumb(stored, cx);
    }

    fn reload_thumb(&mut self, stored: String, cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        let key = image_cache::tray_key(owner, &stored, self.tray.scale);
        let Some(source) = self.tray.sources.get(&stored).cloned() else {
            return;
        };
        if self.tray.pending.contains(&stored)
            || self.tray.failed.contains(&stored)
            || ImageCache::contains(cx, &key)
            || !ImageCache::may_fetch(cx, &key, owner)
        {
            return;
        }
        self.tray.pending.insert(stored.clone());
        cx.spawn(async move |this, cx| {
            let decoding = key.clone();
            let decoded = cx
                .background_spawn(async move {
                    let bytes = match source {
                        ThumbSource::Pasted(bytes) => Some(bytes.to_vec()),
                        ThumbSource::Local(path) => {
                            image_cache::read_source(&path, THUMB_SOURCE_MAX).await
                        }
                    };
                    match bytes {
                        Some(bytes) => {
                            let fetched = Fetched {
                                bytes,
                                width: 0,
                                height: 0,
                            };
                            image_cache::decode(fetched, &decoding).await.ok()
                        }
                        None => None,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.tray.pending.remove(&stored);
                match decoded {
                    Some(decoded) => {
                        let owner = cx.entity_id();
                        ImageCache::insert(cx, key, decoded.image, owner);
                    }
                    None => {
                        this.tray.failed.insert(stored);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn thumbs(&mut self, cx: &mut Context<Self>) -> Vec<Option<Arc<RenderImage>>> {
        let owner = cx.entity_id();
        ImageCache::begin_frame(cx, owner);
        let images: Vec<String> = self
            .attachments
            .iter()
            .filter(|a| a.kind == AttachmentKind::Image)
            .map(|a| a.path.clone())
            .collect();
        self.tray.sources.retain(|path, _| images.contains(path));
        self.tray.failed.retain(|path| images.contains(path));
        self.attachments
            .clone()
            .iter()
            .map(|a| {
                (a.kind == AttachmentKind::Image)
                    .then(|| {
                        let key = image_cache::tray_key(owner, &a.path, self.tray.scale);
                        let image = ImageCache::get(cx, &key, owner);
                        if image.is_none() {
                            self.reload_thumb(a.path.clone(), cx);
                        }
                        image
                    })
                    .flatten()
            })
            .collect()
    }

    pub(super) fn set_thumb_scale(&mut self, scale: f32) {
        self.tray.scale = image_cache::scale_key(scale);
    }

    /// `importDroppedPaths`: an image is copied into the session's attachments, a file is attached by path.
    pub(crate) fn import(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let remote = matches!(self.connection.read(cx).target(), Target::Remote(_));
        for path in paths {
            let shown = path.display().to_string();
            let name = base_name(&shown).to_string();
            if shown.chars().any(char::is_control) {
                self.error = Some(crate::error::UiError::local(format!(
                    "Can't attach {}: its name has a line break or another control character.",
                    name.escape_debug()
                )));
                continue;
            }
            if !is_image(&path) {
                self.attachments.push(Attachment {
                    path: shown,
                    name,
                    kind: AttachmentKind::File,
                });
                continue;
            }
            let id = self.workstream.id.clone();
            let file_name = name.clone();
            let local = path.clone();
            self.rpc(
                cx,
                move |c| {
                    Box::pin(async move {
                        // A remote server can't read this machine's path, so the bytes go instead.
                        if remote {
                            let bytes = tokio::fs::read(&path)
                                .await
                                .map_err(|e| WireError::internal(e.to_string()))?;
                            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                            c.save_attachment(id, file_name, data).await
                        } else {
                            c.import_attachment(id, shown).await
                        }
                    })
                },
                move |this, result, cx| {
                    match result {
                        Ok(stored) => {
                            this.load_thumb_from(local, stored.clone(), cx);
                            this.attachments.push(Attachment {
                                path: stored,
                                name,
                                kind: AttachmentKind::Image,
                            })
                        }
                        Err(e) => this.error = Some(crate::error::UiError::from(e)),
                    }
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    pub fn attached(&self) -> impl Iterator<Item = &str> {
        self.attachments.iter().map(|a| a.path.as_str())
    }

    /// `attachDocToShell` and `detachDocFromShell`: a doc rides as a file chip.
    pub fn toggle_doc(&mut self, path: &str, name: String, cx: &mut Context<Self>) {
        match self.attachments.iter().position(|a| a.path == path) {
            Some(at) => drop(self.attachments.remove(at)),
            None => self.attachments.push(Attachment {
                path: path.to_string(),
                name,
                kind: AttachmentKind::File,
            }),
        }
        cx.notify();
    }

    /// "Add files…" or "Add screenshots…"; the prompt has no type filter, so screenshots keep images.
    pub(super) fn pick_files(&mut self, images: bool, cx: &mut Context<Self>) {
        self.open = Popup::None;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let paths = paths
                .into_iter()
                .filter(|p| !images || is_image(p))
                .collect();
            let _ = this.update(cx, |this, cx| this.import(paths, cx));
        })
        .detach();
        cx.notify();
    }
}

fn is_image(path: &Path) -> bool {
    AttachmentKind::of(&path.to_string_lossy()) == AttachmentKind::Image
}

fn png_bytes(image: &Image, svg: gpui::SvgRenderer) -> Option<Vec<u8>> {
    if image.format == ImageFormat::Png {
        return Some(image.bytes.clone());
    }
    let decoded = image.to_image_data(svg).ok()?;
    let size = decoded.size(0);
    let mut rgba = decoded.as_bytes(0)?.to_vec();
    // GPUI decodes to BGRA.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let (w, h) = (
        u32::try_from(size.width.0).ok()?,
        u32::try_from(size.height.0).ok()?,
    );
    hyprlayer_client::attachments::encode_png(w, h, &rgba)
}
