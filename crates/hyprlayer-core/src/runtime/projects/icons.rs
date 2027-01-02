use std::collections::HashSet;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hyprlayer_models::RuntimeEvent;
use image::DynamicImage;
use image::imageops::FilterType;
use sha2::{Digest as _, Sha256};

use crate::error::{CoreError, Result};
use crate::runtime::image_format::ImageFormat;
use crate::runtime::image_scale::{self, FULL_MAX_EDGE, ImageFit, ScaleError};
use crate::runtime::session_images::SCALES;
use crate::store::{Db, ProjectIcon};

use super::{ProjectService, ProjectView, blocking, ensure_running};

pub const MAX_PROJECT_ICON_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_STORED_ICON_BYTES: u64 = 256 * 1024;
const ICON_EDGE: u32 = 128;
const MAX_COVER_PIXELS: u64 = FULL_MAX_EDGE as u64 * ICON_EDGE as u64;
pub const MAX_PROJECT_ICON_MEGAPIXELS: u64 = image_scale::pixels_always_within_budget(
    MAX_PROJECT_ICON_SOURCE_BYTES as u64,
    MAX_COVER_PIXELS,
) / 1_000_000;
const ICONS_DIR: &str = "project-icons";

static ICON_FILES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn not_found(path: &str) -> CoreError {
    CoreError::ProjectNotFound {
        path: path.to_string(),
    }
}

fn too_many_pixels() -> CoreError {
    CoreError::ProjectIconTooManyPixels {
        max_megapixels: MAX_PROJECT_ICON_MEGAPIXELS,
    }
}

fn refused(error: ScaleError) -> CoreError {
    match error {
        ScaleError::TooLarge => too_many_pixels(),
        ScaleError::Undecodable => CoreError::ProjectIconUnsupported,
    }
}

fn cover(width: u32, height: u32) -> ImageFit {
    let short = u64::from(width.min(height).max(1));
    let edge = |side: u32| {
        u32::try_from((u64::from(side) * u64::from(ICON_EDGE)).div_ceil(short))
            .unwrap_or(FULL_MAX_EDGE)
            .min(FULL_MAX_EDGE)
    };
    ImageFit {
        max_width: edge(width),
        max_height: edge(height),
    }
}

fn centre_square(image: DynamicImage) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    let side = width.min(height);
    let square = image.crop_imm((width - side) / 2, (height - side) / 2, side, side);
    match side == ICON_EDGE {
        true => square,
        false => square.resize_exact(ICON_EDGE, ICON_EDGE, FilterType::Triangle),
    }
}

async fn square_png(source: Vec<u8>) -> Result<Vec<u8>> {
    let len = source.len() as u64;
    let hold = SCALES.hold(len).await.ok_or_else(too_many_pixels)?;
    let (width, height) = image_scale::dimensions(&source).map_err(refused)?;
    let head = image_scale::header(&source, cover(width, height), len)
        .and_then(|head| head.encoding(false))
        .map_err(refused)?;
    let mut hold = hold.hold_only(len);
    let hold = match SCALES.try_memory(head.peak_bytes()) {
        Some(peak) => {
            hold.add_memory(peak);
            hold
        }
        None => {
            drop(hold);
            SCALES
                .hold_answer(0, head.reservation())
                .await
                .ok_or_else(too_many_pixels)?
        }
    };
    let running = SCALES
        .running_for(head.peak_bytes())
        .await
        .ok_or_else(too_many_pixels)?;
    blocking(move || {
        let squared = image_scale::scale_image(&source, &head).map(centre_square);
        drop((source, running, hold));
        squared
            .and_then(|image| image_scale::encode_png(image.into_rgba8()))
            .map_err(refused)
    })
    .await
}

fn stored(dir: &Path, hash: &str) -> PathBuf {
    dir.join(format!("{hash}.png"))
}

fn write_icon(dir: &Path, hash: &str, png: &[u8]) -> Result<()> {
    let path = stored(dir, hash);
    if read_icon(&path).is_some_and(|kept| kept == png) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let staged = dir.join(format!("{hash}.png.part"));
    std::fs::write(&staged, png)?;
    std::fs::rename(&staged, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })?;
    Ok(())
}

fn read_icon(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_STORED_ICON_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_STORED_ICON_BYTES
        && ImageFormat::sniff(&bytes) == Some(ImageFormat::Png))
    .then_some(bytes)
}

struct Upload {
    png: Vec<u8>,
    expected: ProjectIcon,
}

fn replace_icon(
    db: &Db,
    dir: &Path,
    path: &str,
    icon: &ProjectIcon,
    upload: Option<Upload>,
) -> Result<ProjectIcon> {
    if let (ProjectIcon::Image { image }, Some(upload)) = (icon, upload) {
        let current = db
            .get_project_record(path)?
            .ok_or_else(|| not_found(path))?
            .icon;
        if current != upload.expected {
            return Err(CoreError::ProjectIconStale);
        }
        write_icon(dir, image, &upload.png)?;
    }
    db.set_project_icon(path, icon)?
        .ok_or_else(|| not_found(path))
}

fn named_images(db: &Db) -> Result<HashSet<String>> {
    Ok(db
        .list_projects()?
        .into_iter()
        .filter_map(|project| match project.icon {
            ProjectIcon::Image { image } => Some(image),
            _ => None,
        })
        .collect())
}

fn sweep(db: &Db, dir: &Path) {
    let (Ok(named), Ok(entries)) = (named_images(db), std::fs::read_dir(dir)) else {
        return;
    };
    let kept = |file: &Path| {
        file.extension().is_some_and(|ext| ext == "png")
            && file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| named.contains(stem))
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| !kept(file))
        .for_each(|file| {
            let _ = std::fs::remove_file(file);
        });
}

impl ProjectService<'_> {
    fn icons_dir(&self) -> PathBuf {
        self.runtime.paths.app_data_dir.join(ICONS_DIR)
    }

    pub async fn set_icon(&self, path: &str, icon: ProjectIcon) -> Result<ProjectView> {
        ensure_running(self.runtime)?;
        if matches!(icon, ProjectIcon::Image { .. }) {
            return Err(CoreError::ProjectIconNeedsUpload);
        }
        self.store_icon(path, icon, None).await?;
        self.find(path).await?.ok_or_else(|| not_found(path))
    }

    pub async fn upload_icon(
        &self,
        path: &str,
        data: &str,
        expected: ProjectIcon,
    ) -> Result<ProjectIcon> {
        ensure_running(self.runtime)?;
        if data.len() > MAX_PROJECT_ICON_SOURCE_BYTES.div_ceil(3) * 4 {
            return Err(CoreError::ProjectIconTooLarge);
        }
        let (db, key) = (self.runtime.db.clone(), path.to_string());
        if blocking(move || db.get_project_record(&key))
            .await?
            .is_none()
        {
            return Err(not_found(path));
        }
        let source = B64
            .decode(data)
            .map_err(|_| CoreError::ProjectIconUnsupported)?;
        if source.len() > MAX_PROJECT_ICON_SOURCE_BYTES {
            return Err(CoreError::ProjectIconTooLarge);
        }
        if !matches!(
            ImageFormat::sniff(&source),
            Some(ImageFormat::Png | ImageFormat::Jpeg)
        ) {
            return Err(CoreError::ProjectIconUnsupported);
        }
        let png = square_png(source).await?;
        let icon = ProjectIcon::Image {
            image: format!("{:x}", Sha256::digest(&png)),
        };
        self.store_icon(path, icon.clone(), Some(Upload { png, expected }))
            .await?;
        Ok(icon)
    }

    pub async fn icon_image(&self, path: &str) -> Result<Option<Vec<u8>>> {
        ensure_running(self.runtime)?;
        let (db, key, dir) = (self.runtime.db.clone(), path.to_string(), self.icons_dir());
        blocking(move || {
            Ok(match db.get_project_record(&key)?.map(|r| r.icon) {
                Some(ProjectIcon::Image { image }) => read_icon(&stored(&dir, &image)),
                _ => None,
            })
        })
        .await
    }

    async fn store_icon(
        &self,
        path: &str,
        icon: ProjectIcon,
        upload: Option<Upload>,
    ) -> Result<()> {
        let _files = ICON_FILES.lock().await;
        let (db, key, dir) = (self.runtime.db.clone(), path.to_string(), self.icons_dir());
        let next = icon.clone();
        let replaced = blocking(move || {
            let replaced = replace_icon(&db, &dir, &key, &next, upload);
            sweep(&db, &dir);
            replaced
        })
        .await?;
        if replaced != icon {
            let _ = self.runtime.events.send(RuntimeEvent::ProjectsChanged);
        }
        Ok(())
    }

    pub(super) async fn sweep_icons(&self) {
        let _files = ICON_FILES.lock().await;
        let (db, dir) = (self.runtime.db.clone(), self.icons_dir());
        let _ = blocking(move || {
            sweep(&db, &dir);
            Ok(())
        })
        .await;
    }
}
