//! Image optimization: every local raster image referenced by an `<img>` tag
//! is converted to WebP at several widths and the tag is rewritten to use
//! `srcset`/`sizes`. Encoded variants are cached on disk between builds.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader};
use lol_html::{RewriteStrSettings, element, rewrite_str};
use rayon::prelude::*;

use crate::config;
use crate::output::Output;

const SKIP_ATTR: &str = "data-no-optimize";
const IN_PICTURE_ATTR: &str = "data-rustle-in-picture";

#[derive(Clone, Copy)]
struct Info {
    width: u32,
    height: u32,
}

struct Job {
    source: PathBuf,
    width: u32,
    height: u32,
    /// Encode every frame (GIF sources) rather than a still image.
    animated: bool,
}

pub struct Images {
    config: config::Images,
    source_root: PathBuf,
    /// The site's own absolute URL; images addressed through it are local.
    site_url: String,
    info: Mutex<HashMap<PathBuf, Option<Info>>>,
    /// Output path (relative to the site root) -> what to generate there.
    jobs: Mutex<BTreeMap<String, Job>>,
}

#[derive(Default)]
pub struct Stats {
    pub variants: usize,
    pub encoded: usize,
}

impl Images {
    pub fn new(config: &config::Images, source_root: &Path, site_url: &str) -> Images {
        Images {
            config: config.clone(),
            source_root: source_root.to_path_buf(),
            site_url: site_url.trim_end_matches('/').to_string(),
            info: Mutex::new(HashMap::new()),
            jobs: Mutex::new(BTreeMap::new()),
        }
    }

    /// Rewrites `<img>` tags in a rendered page. `page_url` is used to
    /// resolve relative image paths.
    pub fn rewrite_html(&self, html: &str, page_url: &str) -> Result<String> {
        if !self.config.enabled {
            return Ok(html.to_string());
        }
        let settings = RewriteStrSettings::new()
            // Art-directed images are the author's business.
            .append_element_content_handler(element!("picture img", |el| {
                el.set_attribute(IN_PICTURE_ATTR, "")?;
                Ok(())
            }))
            .append_element_content_handler(element!("img[src]", |el| {
                if el.has_attribute(IN_PICTURE_ATTR) {
                    el.remove_attribute(IN_PICTURE_ATTR);
                    return Ok(());
                }
                if el.has_attribute(SKIP_ATTR) {
                    el.remove_attribute(SKIP_ATTR);
                    return Ok(());
                }
                if el.has_attribute("srcset") {
                    return Ok(());
                }
                let src = el.get_attribute("src").unwrap_or_default();
                let Some(plan) = self.plan(&src, page_url) else {
                    return Ok(());
                };
                el.set_attribute("src", &plan.src)?;
                if plan.srcset.len() > 1 {
                    let srcset: Vec<String> = plan
                        .srcset
                        .iter()
                        .map(|(url, w)| format!("{} {}w", url.replace(' ', "%20"), w))
                        .collect();
                    el.set_attribute("srcset", &srcset.join(", "))?;
                    if !el.has_attribute("sizes") {
                        // Never ask for more pixels than the image is displayed at.
                        let declared = el
                            .get_attribute("width")
                            .and_then(|w| w.trim().trim_end_matches("px").parse::<u32>().ok());
                        let sizes = match declared {
                            Some(w) => format!("(max-width: {w}px) 100vw, {w}px"),
                            None => self.config.sizes.clone(),
                        };
                        el.set_attribute("sizes", &sizes)?;
                    }
                }
                if !el.has_attribute("width") && !el.has_attribute("height") {
                    el.set_attribute("width", &plan.info.width.to_string())?;
                    el.set_attribute("height", &plan.info.height.to_string())?;
                }
                if self.config.lazy
                    && !el.has_attribute("loading")
                    && !el.has_attribute("fetchpriority")
                {
                    el.set_attribute("loading", "lazy")?;
                    el.set_attribute("decoding", "async")?;
                }
                Ok(())
            }));
        rewrite_str(html, settings).map_err(|e| anyhow!("rewriting images: {e}"))
    }

    fn plan(&self, src: &str, page_url: &str) -> Option<Plan> {
        // `https://example.com/assets/a.png` on example.com is a local file.
        let src = match src.trim().strip_prefix(&self.site_url) {
            Some(path) if !self.site_url.is_empty() && path.starts_with('/') => path,
            _ => src,
        };
        let rel = resolve_local(src, page_url)?;
        let ext = Path::new(&rel).extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
            return None;
        }
        let animated = ext == "gif";
        let path = self.source_root.join(&rel);
        let info = self.info(&path)?;

        let rel_path = Path::new(&rel);
        let dir = rel_path.parent().and_then(Path::to_str).unwrap_or("");
        let stem = rel_path.file_stem()?.to_str()?;
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };

        let mut srcset = Vec::new();
        let mut jobs = self.jobs.lock().unwrap();
        let widths = if animated {
            // Animations are converted once, at their own size (capped at the
            // largest configured width): encoding every frame at several
            // widths costs far more than it saves.
            let max = self
                .config
                .widths
                .iter()
                .copied()
                .max()
                .unwrap_or(info.width);
            vec![info.width.min(max)]
        } else {
            plan_widths(info.width, &self.config.widths)
        };
        for width in widths {
            // A full-size WebP source is used as is rather than re-encoded.
            if width == info.width && ext == "webp" {
                srcset.push((format!("/{rel}"), width));
                continue;
            }
            let height = ((info.height as u64 * width as u64 + info.width as u64 / 2)
                / info.width as u64)
                .max(1) as u32;
            let mut out = format!("{prefix}{stem}.{width}w.webp");
            if jobs.get(&out).is_some_and(|job| job.source != path) {
                // `photo.png` and `photo.jpg` in one directory.
                out = format!("{prefix}{stem}.{ext}.{width}w.webp");
            }
            jobs.entry(out.clone()).or_insert_with(|| Job {
                source: path.clone(),
                width,
                height,
                animated,
            });
            srcset.push((format!("/{out}"), width));
        }
        // Fallback for clients that ignore srcset: a mid-sized variant.
        let src = srcset
            .iter()
            .find(|(_, w)| *w >= 800)
            .or(srcset.last())
            .map(|(url, _)| url.replace(' ', "%20"))?;
        Some(Plan { src, srcset, info })
    }

    fn info(&self, path: &Path) -> Option<Info> {
        if let Some(cached) = self.info.lock().unwrap().get(path) {
            return *cached;
        }
        let info = probe(path);
        self.info.lock().unwrap().insert(path.to_path_buf(), info);
        info
    }

    /// Encodes all variants requested during rendering (using the cache where
    /// possible) and places them in the output directory.
    pub fn run(&self, output: &Output, cache_root: &Path) -> Result<Stats> {
        let cache_dir = cache_root.join("images");
        fs::create_dir_all(&cache_dir)?;

        let mut by_source: BTreeMap<&Path, Vec<(&str, &Job)>> = BTreeMap::new();
        let jobs = self.jobs.lock().unwrap();
        for (out, job) in jobs.iter() {
            by_source.entry(&job.source).or_default().push((out, job));
        }
        let quality = self.config.quality.clamp(0.0, 100.0);

        let encoded: Vec<usize> = by_source
            .par_iter()
            .map(|(source, variants)| -> Result<usize> {
                let bytes =
                    fs::read(source).with_context(|| format!("reading {}", source.display()))?;
                let hash = blake3::hash(&bytes).to_hex();
                let mut decoded: Option<DynamicImage> = None;
                let mut encoded = 0;
                for (out, job) in variants {
                    let kind = if job.animated { "-anim" } else { "" };
                    let cached = cache_dir.join(format!(
                        "{}-{}w-q{}{kind}.webp",
                        &hash[..32],
                        job.width,
                        quality
                    ));
                    if !cached.exists() {
                        let data = if job.animated {
                            encode_animation(&bytes, job.width, job.height, quality)
                                .with_context(|| format!("converting {}", source.display()))?
                        } else {
                            if decoded.is_none() {
                                decoded =
                                    Some(decode(&bytes).with_context(|| {
                                        format!("decoding {}", source.display())
                                    })?);
                            }
                            encode(decoded.as_ref().unwrap(), job.width, job.height, quality)
                                .with_context(|| format!("encoding {}", source.display()))?
                        };
                        // Write-then-rename so an interrupted build cannot
                        // leave a truncated file in the cache.
                        let tmp = cached.with_extension(format!("tmp{}", std::process::id()));
                        fs::write(&tmp, data)?;
                        fs::rename(&tmp, &cached)?;
                        encoded += 1;
                    }
                    output.copy(&cached, out)?;
                }
                Ok(encoded)
            })
            .collect::<Result<_>>()?;

        Ok(Stats {
            variants: jobs.len(),
            encoded: encoded.iter().sum(),
        })
    }
}

struct Plan {
    src: String,
    srcset: Vec<(String, u32)>,
    info: Info,
}

/// Widths to generate for an image `original` pixels wide: the configured
/// widths that are meaningfully smaller, plus the original width (capped at
/// the largest configured width).
fn plan_widths(original: u32, configured: &[u32]) -> Vec<u32> {
    let max = configured.iter().copied().max().unwrap_or(original);
    let top = original.min(max);
    let mut widths: Vec<u32> = configured
        .iter()
        .copied()
        .filter(|w| *w > 0 && (*w as u64) * 4 <= (top as u64) * 3)
        .collect();
    widths.push(top);
    widths.sort_unstable();
    widths.dedup();
    widths
}

/// Maps an `src` attribute to a path relative to the source root, or `None`
/// for remote URLs, data URIs and anything else that is not a plain local path.
fn resolve_local(src: &str, page_url: &str) -> Option<String> {
    let src = src.trim();
    if src.is_empty()
        || src.contains("://")
        || src.starts_with("//")
        || src.starts_with("data:")
        || src.contains(['?', '#'])
    {
        return None;
    }
    let src = src.replace("%20", " ");
    if src.contains('%') {
        return None;
    }
    let joined = if let Some(abs) = src.strip_prefix('/') {
        abs.to_string()
    } else {
        let base = page_url.rsplit_once('/').map_or("", |(dir, _)| dir);
        format!("{}/{}", base.trim_start_matches('/'), src)
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn rotates(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Reads an image's displayed dimensions. Returns `None` for files that are
/// missing, unreadable or animated (animations are left untouched).
fn probe(path: &Path) -> Option<Info> {
    if !path.is_file() {
        return None;
    }
    let is_webp = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("webp"));
    if is_webp {
        let bytes = fs::read(path).ok()?;
        let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
        if decoder.has_animation() {
            return None;
        }
        let (width, height) = decoder.dimensions();
        return Some(Info { width, height });
    }
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (mut width, mut height) = decoder.dimensions();
    if rotates(orientation) {
        std::mem::swap(&mut width, &mut height);
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some(Info { width, height })
}

fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn encode(image: &DynamicImage, width: u32, height: u32, quality: f32) -> Result<Vec<u8>> {
    let resized = if image.width() == width && image.height() == height {
        image.clone()
    } else {
        image.resize_exact(width, height, image::imageops::FilterType::Lanczos3)
    };
    let memory = if resized.color().has_alpha() {
        let rgba = resized.to_rgba8();
        webp::Encoder::from_rgba(&rgba, width, height).encode(quality)
    } else {
        let rgb = resized.to_rgb8();
        webp::Encoder::from_rgb(&rgb, width, height).encode(quality)
    };
    if memory.is_empty() {
        return Err(anyhow!("WebP encoder produced no output"));
    }
    Ok(memory.to_vec())
}

/// Owns a libwebp animation encoder and frees it on drop.
struct AnimEncoder(*mut libwebp_sys::WebPAnimEncoder);

impl Drop for AnimEncoder {
    fn drop(&mut self) {
        // SAFETY: the pointer came from WebPAnimEncoderNew and is freed once.
        unsafe { libwebp_sys::WebPAnimEncoderDelete(self.0) }
    }
}

/// Converts an animated GIF to an animated WebP, one frame at a time so that
/// long animations are never held in memory uncompressed.
fn encode_animation(bytes: &[u8], width: u32, height: u32, quality: f32) -> Result<Vec<u8>> {
    use image::AnimationDecoder;
    use libwebp_sys as sys;

    let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
    let mut config = sys::WebPConfig::new().map_err(|_| anyhow!("WebP config init failed"))?;
    config.quality = quality;
    // SAFETY: the options struct is plain data that the Init call fills in
    // completely (checked below) before it is read.
    let abi = sys::WebPGetMuxABIVersion();
    let mut options = unsafe {
        let mut options = std::mem::MaybeUninit::<sys::WebPAnimEncoderOptions>::uninit();
        if sys::WebPAnimEncoderOptionsInitInternal(options.as_mut_ptr(), abi) == 0 {
            return Err(anyhow!("WebP options init failed"));
        }
        options.assume_init()
    };
    // Let the encoder pick lossy or lossless per frame: screen recordings
    // and plots are often smaller (and sharper) lossless.
    options.allow_mixed = 1;

    // SAFETY: `options` is initialised; the result is checked for null.
    let encoder =
        unsafe { sys::WebPAnimEncoderNewInternal(width as i32, height as i32, &options, abi) };
    if encoder.is_null() {
        return Err(anyhow!("could not create a WebP animation encoder"));
    }
    let encoder = AnimEncoder(encoder);

    let mut timestamp_ms: i32 = 0;
    let mut frames = 0;
    for frame in decoder.into_frames() {
        let frame = frame?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let mut delay = numer.checked_div(denom).unwrap_or(0);
        // Browsers play GIF frames with a delay of 10ms or less at 100ms.
        if delay <= 10 {
            delay = 100;
        }
        let mut buffer = frame.into_buffer();
        if buffer.width() != width || buffer.height() != height {
            buffer = image::imageops::resize(
                &buffer,
                width,
                height,
                image::imageops::FilterType::Lanczos3,
            );
        }
        let mut picture =
            sys::WebPPicture::new().map_err(|_| anyhow!("WebP picture init failed"))?;
        picture.use_argb = 1;
        picture.width = width as i32;
        picture.height = height as i32;
        // SAFETY: `buffer` holds width * height RGBA pixels with a stride of
        // width * 4 bytes. The import copies them into `picture`, which the
        // encoder reads during the Add call only, and which is freed below.
        let ok = unsafe {
            let ok = sys::WebPPictureImportRGBA(&mut picture, buffer.as_ptr(), width as i32 * 4)
                != 0
                && sys::WebPAnimEncoderAdd(encoder.0, &mut picture, timestamp_ms, &config) != 0;
            sys::WebPPictureFree(&mut picture);
            ok
        };
        if !ok {
            return Err(anyhow!("WebP encoder rejected frame {frames}"));
        }
        timestamp_ms = timestamp_ms.saturating_add(delay as i32);
        frames += 1;
    }
    if frames == 0 {
        return Err(anyhow!("the GIF has no frames"));
    }

    let mut data = sys::WebPData {
        bytes: std::ptr::null(),
        size: 0,
    };
    // SAFETY: a null picture marks the end of the animation; `data` is
    // filled by Assemble, copied, and then released with WebPDataClear.
    unsafe {
        let ok = sys::WebPAnimEncoderAdd(
            encoder.0,
            std::ptr::null_mut(),
            timestamp_ms,
            std::ptr::null(),
        ) != 0
            && sys::WebPAnimEncoderAssemble(encoder.0, &mut data) != 0;
        if !ok || data.bytes.is_null() {
            sys::WebPDataClear(&mut data);
            return Err(anyhow!("could not assemble the WebP animation"));
        }
        let out = std::slice::from_raw_parts(data.bytes, data.size).to_vec();
        sys::WebPDataClear(&mut data);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_never_upscale() {
        let cfg = [480, 800, 1200, 1600];
        assert_eq!(plan_widths(4000, &cfg), vec![480, 800, 1200, 1600]);
        assert_eq!(plan_widths(1000, &cfg), vec![480, 1000]);
        assert_eq!(plan_widths(600, &cfg), vec![600]);
        assert_eq!(plan_widths(300, &cfg), vec![300]);
        assert_eq!(plan_widths(1600, &cfg), vec![480, 800, 1200, 1600]);
    }

    #[test]
    fn local_paths() {
        assert_eq!(resolve_local("/a/b.png", "/x/").as_deref(), Some("a/b.png"));
        assert_eq!(
            resolve_local("b.png", "/x/y/").as_deref(),
            Some("x/y/b.png")
        );
        assert_eq!(
            resolve_local("../b.png", "/x/y/").as_deref(),
            Some("x/b.png")
        );
        assert_eq!(resolve_local("../../../b.png", "/x/"), None);
        assert_eq!(resolve_local("https://e.com/a.png", "/"), None);
        assert_eq!(resolve_local("//e.com/a.png", "/"), None);
        assert_eq!(resolve_local("data:image/png;base64,AAAA", "/"), None);
    }
}
