//! Site configuration, read from `rustle.toml` in the source directory.

use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

pub const CONFIG_FILE: &str = "rustle.toml";
pub const CACHE_DIR: &str = ".rustle-cache";

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Site title, used by the feed and available as `site.title`.
    pub title: String,
    /// Absolute base URL without a trailing slash, e.g. `https://example.com`.
    pub url: String,
    pub description: String,
    pub author: String,

    pub output: String,
    pub posts_dir: String,
    pub layouts_dir: String,
    pub includes_dir: String,
    pub data_dir: String,
    pub sass_dir: String,

    /// Paths (relative to the source root, `*` and `**` wildcards allowed)
    /// that are never read or copied.
    pub exclude: Vec<String>,
    /// Paths that are copied even though they start with `_` or `.`.
    pub include: Vec<String>,

    /// URL pattern for posts. Placeholders: `:year :month :day :slug`.
    pub permalink: String,
    pub excerpt_separator: String,

    pub pagination: Pagination,
    pub images: Images,
    pub markdown: Markdown,
    pub math: Math,
    pub highlight: Highlight,
    pub sass: Sass,
    pub feed: Feed,
    pub sitemap: Sitemap,

    /// Any other top-level keys are exposed to templates as `site.<key>`.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            title: String::new(),
            url: String::new(),
            description: String::new(),
            author: String::new(),
            output: "_site".into(),
            posts_dir: "_posts".into(),
            layouts_dir: "_layouts".into(),
            includes_dir: "_includes".into(),
            data_dir: "_data".into(),
            sass_dir: "_sass".into(),
            exclude: Vec::new(),
            include: Vec::new(),
            permalink: "/:year/:month/:day/:slug/".into(),
            excerpt_separator: "<!--more-->".into(),
            pagination: Pagination::default(),
            images: Images::default(),
            markdown: Markdown::default(),
            math: Math::default(),
            highlight: Highlight::default(),
            sass: Sass::default(),
            feed: Feed::default(),
            sitemap: Sitemap::default(),
            extra: toml::Table::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Pagination {
    pub per_page: usize,
    /// Appended to the paginated page's URL for page 2 and up.
    pub permalink: String,
    /// Title of page 2 and up. Placeholders: `:title :num`.
    pub title: String,
}

impl Default for Pagination {
    fn default() -> Self {
        Pagination {
            per_page: 10,
            permalink: "/page/:num/".into(),
            title: ":title - page :num".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Images {
    pub enabled: bool,
    /// Candidate widths in pixels. Images are never upscaled.
    pub widths: Vec<u32>,
    /// WebP quality, 0-100.
    pub quality: f32,
    /// Value of the `sizes` attribute added to optimized images.
    pub sizes: String,
    /// Add `loading="lazy"` to images that do not set a loading priority.
    pub lazy: bool,
}

impl Default for Images {
    fn default() -> Self {
        Images {
            enabled: true,
            widths: vec![480, 800, 1200, 1600],
            quality: 80.0,
            sizes: "100vw".into(),
            lazy: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Markdown {
    /// Curly quotes, en/em dashes and ellipses.
    pub smart_punctuation: bool,
    /// Give headings an `id` derived from their text.
    pub heading_ids: bool,
}

impl Default for Markdown {
    fn default() -> Self {
        Markdown {
            smart_punctuation: true,
            heading_ids: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Math {
    /// Custom LaTeX commands: name (without the backslash) to definition,
    /// with `#1`, `#2`, ... for arguments.
    pub macros: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Highlight {
    /// A built-in theme name (see `rustle themes`) or a path to a `.tmTheme` file.
    pub theme: String,
}

impl Default for Highlight {
    fn default() -> Self {
        Highlight {
            theme: "InspiredGitHub".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Sass {
    /// `compressed` or `expanded`.
    pub style: String,
}

impl Default for Sass {
    fn default() -> Self {
        Sass {
            style: "compressed".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Feed {
    pub enabled: bool,
    pub path: String,
    pub limit: usize,
}

impl Default for Feed {
    fn default() -> Self {
        Feed {
            enabled: true,
            path: "feed.xml".into(),
            limit: 20,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Sitemap {
    pub enabled: bool,
}

impl Default for Sitemap {
    fn default() -> Self {
        Sitemap { enabled: true }
    }
}

impl Config {
    /// Loads `rustle.toml` from `source`, falling back to defaults if absent.
    pub fn load(source: &Path) -> Result<Config> {
        let path = source.join(CONFIG_FILE);
        let mut config = if path.exists() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?
        } else {
            Config::default()
        };
        config.url = config.url.trim_end_matches('/').to_string();
        Ok(config)
    }
}
