//! Discovers and loads the source tree: posts, pages, data files, Sass
//! entry points and static files.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::config::{CACHE_DIR, CONFIG_FILE, Config};
use crate::markdown::slugify;

/// File extensions that are checked for front matter and rendered if they
/// have it. Everything else is copied verbatim.
const TEMPLATED_EXTENSIONS: &[&str] = &["md", "markdown", "html", "htm", "xml", "txt", "json"];

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Post,
    Page,
}

#[derive(Debug, Clone)]
pub struct Page {
    /// Path relative to the source root, with forward slashes.
    pub source: String,
    pub kind: Kind,
    pub front: Map<String, Value>,
    pub body: String,
    pub is_markdown: bool,
    pub url: String,
    /// Output file relative to the output root.
    pub output: String,
    pub date: Option<DateTime<FixedOffset>>,
    pub slug: String,
    /// Rendered body (before the layout is applied).
    pub content: String,
    pub excerpt: String,
}

impl Page {
    pub fn title(&self) -> &str {
        self.front
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    pub fn layout(&self) -> Option<&str> {
        match self.front.get("layout") {
            Some(Value::String(s)) if !s.is_empty() && s != "none" => Some(s),
            _ => None,
        }
    }

    pub fn flag(&self, key: &str) -> Option<bool> {
        self.front.get(key).and_then(Value::as_bool)
    }

    /// The value templates see as `page` (and as an entry of `site.posts`).
    pub fn to_value(&self) -> Value {
        let mut map = self.front.clone();
        map.insert("url".into(), self.url.clone().into());
        map.insert("path".into(), self.source.clone().into());
        map.insert("slug".into(), self.slug.clone().into());
        if let Some(date) = self.date {
            map.insert("date".into(), date.to_rfc3339().into());
        }
        map.insert("content".into(), self.content.clone().into());
        map.insert("excerpt".into(), self.excerpt.clone().into());
        Value::Object(map)
    }
}

pub struct StaticFile {
    pub path: PathBuf,
    /// Output path relative to the output root.
    pub rel: String,
}

pub struct Site {
    pub posts: Vec<Page>,
    pub pages: Vec<Page>,
    pub static_files: Vec<StaticFile>,
    /// Sass entry points: (source file, output path).
    pub stylesheets: Vec<(PathBuf, String)>,
    pub data: Map<String, Value>,
}

/// Splits `---` delimited YAML front matter from the rest of a file.
/// Returns `None` if the text does not start with front matter.
pub fn split_front_matter(text: &str) -> Result<Option<(Map<String, Value>, &str)>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok(None);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let yaml = &rest[..offset];
            let body = &rest[offset + line.len()..];
            let front = if yaml.trim().is_empty() {
                Map::new()
            } else {
                match serde_yaml_ng::from_str::<Value>(yaml).context("parsing front matter")? {
                    Value::Object(map) => map,
                    Value::Null => Map::new(),
                    _ => bail!("front matter must be a mapping"),
                }
            };
            return Ok(Some((front, body)));
        }
        offset += line.len();
    }
    Ok(None)
}

fn parse_date(value: &str) -> Option<DateTime<FixedOffset>> {
    let value = value.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        return Some(dt);
    }
    for format in ["%Y-%m-%d %H:%M:%S %z", "%Y-%m-%d %H:%M %z"] {
        if let Ok(dt) = DateTime::parse_from_str(value, format) {
            return Some(dt);
        }
    }
    let utc = FixedOffset::east_opt(0).unwrap();
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(value, format) {
            return utc.from_local_datetime(&dt).single();
        }
    }
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
    utc.from_local_datetime(&date.and_hms_opt(0, 0, 0)?)
        .single()
}

/// Turns a simple wildcard pattern into a regex matching a relative path or
/// anything beneath it.
fn pattern_regex(pattern: &str) -> Regex {
    let pattern = pattern.trim_matches('/');
    let mut re = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                re.push_str(".*");
            }
            '*' => re.push_str("[^/]*"),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push_str("(/.*)?$");
    Regex::new(&re).expect("escaped pattern is a valid regex")
}

struct Filter {
    exclude: Vec<Regex>,
    include: Vec<Regex>,
    output: Option<String>,
}

impl Filter {
    fn new(config: &Config, source: &Path, output: &Path) -> Filter {
        let mut exclude: Vec<Regex> = config.exclude.iter().map(|p| pattern_regex(p)).collect();
        for builtin in ["node_modules", "vendor", CONFIG_FILE] {
            exclude.push(pattern_regex(builtin));
        }
        // An output directory inside the source tree must not be read back in.
        let output = output
            .strip_prefix(source)
            .ok()
            .and_then(Path::to_str)
            .map(|s| s.replace('\\', "/"))
            .filter(|s| !s.is_empty());
        Filter {
            exclude,
            include: config.include.iter().map(|p| pattern_regex(p)).collect(),
            output,
        }
    }

    /// Whether a path (relative, forward slashes) takes part in the build.
    fn allows(&self, rel: &str) -> bool {
        if self.exclude.iter().any(|re| re.is_match(rel)) {
            return false;
        }
        if let Some(out) = &self.output
            && (rel == out || rel.starts_with(&format!("{out}/")))
        {
            return false;
        }
        if rel == CACHE_DIR || rel.starts_with(&format!("{CACHE_DIR}/")) {
            return false;
        }
        let hidden = rel
            .split('/')
            .any(|part| part.starts_with('_') || part.starts_with('.'));
        !hidden || self.include.iter().any(|re| re.is_match(rel))
    }

    /// Whether a hidden directory may contain explicitly included files.
    fn may_contain_included(&self, rel: &str) -> bool {
        self.allows(rel)
            || self.include.iter().any(|re| {
                re.as_str()
                    .starts_with(&format!("^{}/", regex::escape(rel)))
            })
    }
}

fn rel_string(path: &Path, root: &Path) -> Result<String> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_str()
        .map(|s| s.replace('\\', "/"))
        .ok_or_else(|| anyhow!("non-UTF-8 path: {}", path.display()))
}

fn extension(rel: &str) -> String {
    Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// `/blog/` -> `blog/index.html`, `/feed.xml` -> `feed.xml`.
pub fn url_to_output(url: &str) -> String {
    let trimmed = url.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.ends_with('/') {
        format!("{trimmed}index.html")
    } else if Path::new(trimmed).extension().is_none() {
        format!("{trimmed}/index.html")
    } else {
        trimmed.to_string()
    }
}

fn normalize_permalink(permalink: &str) -> String {
    let mut url = permalink.trim().to_string();
    if !url.starts_with('/') {
        url.insert(0, '/');
    }
    url
}

fn load_page(path: &Path, rel: &str, front: Map<String, Value>, body: &str) -> Result<Page> {
    let ext = extension(rel);
    let is_markdown = matches!(ext.as_str(), "md" | "markdown");
    let rel_path = Path::new(rel);
    let stem = rel_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("bad file name: {}", path.display()))?;
    let dir = rel_path.parent().and_then(Path::to_str).unwrap_or("");
    let dir_prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };

    let url = if let Some(Value::String(permalink)) = front.get("permalink") {
        normalize_permalink(permalink)
    } else if is_markdown || matches!(ext.as_str(), "html" | "htm") {
        if stem == "index" {
            format!("/{dir_prefix}")
        } else if stem == "404" {
            // Hosts look for the error page at a fixed file name.
            format!("/{dir_prefix}404.html")
        } else {
            format!("/{dir_prefix}{stem}/")
        }
    } else {
        format!("/{rel}")
    };
    let date = match front.get("date") {
        Some(Value::String(s)) => {
            Some(parse_date(s).ok_or_else(|| anyhow!("unrecognised date `{s}`"))?)
        }
        _ => None,
    };
    Ok(Page {
        source: rel.to_string(),
        kind: Kind::Page,
        output: url_to_output(&url),
        url,
        front,
        body: body.to_string(),
        is_markdown,
        date,
        slug: stem.to_string(),
        content: String::new(),
        excerpt: String::new(),
    })
}

fn load_post(path: &Path, rel: &str, config: &Config) -> Result<Page> {
    let text = fs::read_to_string(path)?;
    let (front, body) = match split_front_matter(&text)? {
        Some((front, body)) => (front, body),
        None => (Map::new(), text.as_str()),
    };
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("bad file name"))?;
    let name = Regex::new(r"^(\d{4}-\d{2}-\d{2})-(.+)$").unwrap();
    let captures = name
        .captures(stem)
        .ok_or_else(|| anyhow!("post file names must look like YYYY-MM-DD-title.md"))?;
    let mut page = load_page(path, rel, front, body)?;
    page.kind = Kind::Post;
    page.slug = match page.front.get("slug") {
        Some(Value::String(s)) => s.clone(),
        _ => captures[2].to_string(),
    };
    if page.date.is_none() {
        page.date =
            Some(parse_date(&captures[1]).ok_or_else(|| anyhow!("invalid date in file name"))?);
    }
    let date = page.date.unwrap();
    if !page.front.contains_key("title") {
        page.front
            .insert("title".into(), page.slug.replace('-', " ").into());
    }
    if !page.front.contains_key("permalink") {
        page.url = config
            .permalink
            .replace(":year", &date.format("%Y").to_string())
            .replace(":month", &date.format("%m").to_string())
            .replace(":day", &date.format("%d").to_string())
            .replace(":slug", &page.slug)
            .replace(":title", &slugify(page.title()));
        page.url = normalize_permalink(&page.url);
        page.output = url_to_output(&page.url);
    }
    Ok(page)
}

fn load_data(dir: &Path) -> Result<Map<String, Value>> {
    let mut data = Map::new();
    if !dir.is_dir() {
        return Ok(data);
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let parse = |text: &str| -> Result<Option<Value>> {
            Ok(match ext.as_str() {
                "yml" | "yaml" => Some(serde_yaml_ng::from_str(text)?),
                "json" => Some(serde_json::from_str(text)?),
                "toml" => Some(serde_json::to_value(toml::from_str::<toml::Value>(text)?)?),
                _ => None,
            })
        };
        if path.is_file() {
            let text = fs::read_to_string(&path)?;
            if let Some(value) =
                parse(&text).with_context(|| format!("parsing {}", path.display()))?
            {
                data.insert(stem.to_string(), value);
            }
        }
    }
    Ok(data)
}

pub struct LoadOptions {
    /// Include posts dated in the future.
    pub future: bool,
}

pub fn load(config: &Config, source: &Path, output: &Path, options: &LoadOptions) -> Result<Site> {
    let filter = Filter::new(config, source, output);
    let mut site = Site {
        posts: Vec::new(),
        pages: Vec::new(),
        static_files: Vec::new(),
        stylesheets: Vec::new(),
        data: load_data(&source.join(&config.data_dir))?,
    };

    // Posts.
    let posts_dir = source.join(&config.posts_dir);
    if posts_dir.is_dir() {
        let now = Utc::now();
        for entry in WalkDir::new(&posts_dir).sort_by_file_name() {
            let entry = entry?;
            let path = entry.path();
            let rel = rel_string(path, source)?;
            if !entry.file_type().is_file()
                || !matches!(extension(&rel).as_str(), "md" | "markdown")
            {
                continue;
            }
            let post = load_post(path, &rel, config).with_context(|| format!("loading {rel}"))?;
            if post.flag("published") == Some(false) {
                continue;
            }
            if !options.future && post.date.is_some_and(|d| d > now) {
                continue;
            }
            site.posts.push(post);
        }
    }
    // Newest first.
    site.posts
        .sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.source.cmp(&b.source)));

    // Everything else.
    let walker = WalkDir::new(source)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let Ok(rel) = rel_string(entry.path(), source) else {
                return false;
            };
            if entry.file_type().is_dir() {
                filter.may_contain_included(&rel)
            } else {
                filter.allows(&rel)
            }
        });
    for entry in walker {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let rel = rel_string(path, source)?;
        let ext = extension(&rel);

        if matches!(ext.as_str(), "scss" | "sass") {
            let out = Path::new(&rel).with_extension("css");
            site.stylesheets
                .push((path.to_path_buf(), rel_string(&out, Path::new(""))?));
            continue;
        }
        if TEMPLATED_EXTENSIONS.contains(&ext.as_str()) {
            // Only files that start with front matter are rendered.
            let mut head = [0u8; 4];
            let starts = {
                use std::io::Read;
                let mut file = fs::File::open(path)?;
                let n = file.read(&mut head)?;
                head[..n].starts_with(b"---")
            };
            if starts {
                let text = fs::read_to_string(path).with_context(|| format!("reading {rel}"))?;
                if let Some((front, body)) =
                    split_front_matter(&text).with_context(|| format!("loading {rel}"))?
                {
                    let page = load_page(path, &rel, front, body)
                        .with_context(|| format!("loading {rel}"))?;
                    if page.flag("published") != Some(false) {
                        site.pages.push(page);
                    }
                    continue;
                }
            }
        }
        site.static_files.push(StaticFile {
            path: path.to_path_buf(),
            rel,
        });
    }
    Ok(site)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter() {
        let (front, body) = split_front_matter("---\ntitle: Hi\ntags: [a, b]\n---\nBody\n")
            .unwrap()
            .unwrap();
        assert_eq!(front["title"], "Hi");
        assert_eq!(front["tags"][1], "b");
        assert_eq!(body, "Body\n");
        assert!(split_front_matter("No front matter").unwrap().is_none());
        let (front, body) = split_front_matter("---\n---\nx").unwrap().unwrap();
        assert!(front.is_empty());
        assert_eq!(body, "x");
    }

    #[test]
    fn output_paths() {
        assert_eq!(url_to_output("/"), "index.html");
        assert_eq!(url_to_output("/blog/"), "blog/index.html");
        assert_eq!(url_to_output("/about"), "about/index.html");
        assert_eq!(url_to_output("/feed.xml"), "feed.xml");
    }

    #[test]
    fn exclude_patterns() {
        let re = pattern_regex("vendor");
        assert!(re.is_match("vendor"));
        assert!(re.is_match("vendor/bundle/x.rb"));
        assert!(!re.is_match("vendors/x"));
        let re = pattern_regex("*.lock");
        assert!(re.is_match("uv.lock"));
        assert!(!re.is_match("a/uv.lock"));
        assert!(pattern_regex("**/*.xcf").is_match("assets/media/a.xcf"));
    }

    #[test]
    fn dates() {
        assert_eq!(
            parse_date("2024-01-31").unwrap().to_rfc3339(),
            "2024-01-31T00:00:00+00:00"
        );
        assert_eq!(
            parse_date("2024-01-31 10:30:00 -0500")
                .unwrap()
                .to_rfc3339(),
            "2024-01-31T10:30:00-05:00"
        );
        assert!(parse_date("yesterday").is_none());
    }
}
