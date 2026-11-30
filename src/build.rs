//! The build pipeline: load the source tree, render bodies and layouts,
//! compile Sass, optimize images, copy static files and write feeds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use minijinja::{Environment, Value as TemplateValue, context};
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::config::{CACHE_DIR, Config};
use crate::content::{self, LoadOptions, Page, Site, url_to_output};
use crate::images::Images;
use crate::markdown::{Markdown, escape_text, protect_code_fences, restore_code_fences};
use crate::output::Output;
use crate::templates;

pub struct BuildOptions {
    pub source: PathBuf,
    /// Overrides the `output` setting from the config file.
    pub output: Option<PathBuf>,
    /// Exposed to templates as `site.environment`.
    pub environment: String,
    pub future: bool,
    /// Inject the dev server's reload script into HTML pages.
    pub live_reload: bool,
}

pub struct Report {
    pub output: PathBuf,
    pub pages: usize,
    pub files: usize,
    pub image_variants: usize,
    pub images_encoded: usize,
    pub removed: usize,
    pub elapsed: Duration,
    pub warnings: Vec<String>,
}

pub const RELOAD_PATH: &str = "/__rustle/version";

fn reload_script() -> String {
    format!(
        "<script>(()=>{{let v;setInterval(async()=>{{try{{const r=await fetch('{RELOAD_PATH}');\
         const t=await r.text();if(v&&v!==t)location.reload();v=t}}catch(e){{}}}},700)}})()</script>"
    )
}

fn to_template<T: serde::Serialize>(value: T) -> TemplateValue {
    TemplateValue::from(minijinja::value::Serde(value))
}

pub fn resolve_output(source: &Path, config: &Config, overridden: Option<&Path>) -> PathBuf {
    match overridden {
        Some(path) => path.to_path_buf(),
        None => source.join(&config.output),
    }
}

/// A page ready to be wrapped in its layout and written.
struct Rendered {
    page: Page,
    paginator: Option<Value>,
    in_sitemap: bool,
}

struct Builder<'a> {
    config: &'a Config,
    env: Environment<'static>,
    markdown: Arc<Markdown>,
}

impl Builder<'_> {
    /// Renders a page's body: templating first, then Markdown.
    fn render_body(
        &self,
        page: &mut Page,
        site: &TemplateValue,
        paginator: Option<&Value>,
    ) -> Result<()> {
        let (source, code) = if page.is_markdown {
            protect_code_fences(&page.body)
        } else {
            (page.body.clone(), Vec::new())
        };
        let ctx = context! {
            page => to_template(page.to_value()),
            site => site,
            paginator => paginator.map(to_template),
        };
        let templated = self
            .env
            .render_named_str(&page.source, &source, ctx)
            .map_err(|e| anyhow!("{}", templates::describe(&e)))?;
        let templated = restore_code_fences(&templated, &code);

        if !page.is_markdown {
            page.content = templated;
            return Ok(());
        }
        page.content = self.markdown.render(&templated);
        page.excerpt = match page.front.get("excerpt") {
            Some(Value::String(custom)) => self.markdown.render(custom),
            _ => {
                let separator = page
                    .front
                    .get("excerpt_separator")
                    .and_then(Value::as_str)
                    .unwrap_or(&self.config.excerpt_separator);
                let head = match templated.find(separator) {
                    Some(at) if !separator.is_empty() => &templated[..at],
                    // No separator: the first paragraph.
                    _ => templated
                        .trim_start()
                        .split("\n\n")
                        .next()
                        .unwrap_or_default(),
                };
                self.markdown.render(head)
            }
        };
        Ok(())
    }

    /// Wraps rendered content in the page's layout, if it has one.
    fn apply_layout(&self, rendered: &Rendered, site: &TemplateValue) -> Result<String> {
        let page = &rendered.page;
        let Some(layout) = page.layout() else {
            return Ok(page.content.clone());
        };
        let name = if Path::new(layout).extension().is_some() {
            layout.to_string()
        } else {
            format!("{layout}.html")
        };
        let template = self
            .env
            .get_template(&name)
            .map_err(|e| anyhow!("layout `{layout}`: {}", templates::describe(&e)))?;
        let ctx = context! {
            content => page.content.as_str(),
            page => to_template(page.to_value()),
            site => site,
            paginator => rendered.paginator.as_ref().map(to_template),
        };
        template
            .render(ctx)
            .map_err(|e| anyhow!("{}", templates::describe(&e)))
    }
}

fn site_value(
    config: &Config,
    site: &Site,
    environment: &str,
    pages: &[Page],
) -> Result<TemplateValue> {
    let mut map = match serde_json::to_value(&config.extra)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    map.insert("title".into(), config.title.clone().into());
    map.insert("url".into(), config.url.clone().into());
    map.insert("description".into(), config.description.clone().into());
    map.insert("author".into(), config.author.clone().into());
    map.insert("environment".into(), environment.into());
    map.insert("time".into(), Utc::now().to_rfc3339().into());
    map.insert("data".into(), Value::Object(site.data.clone()));
    map.insert(
        "posts".into(),
        site.posts
            .iter()
            .map(Page::to_value)
            .collect::<Vec<_>>()
            .into(),
    );
    map.insert(
        "pages".into(),
        pages.iter().map(Page::to_value).collect::<Vec<_>>().into(),
    );
    Ok(to_template(Value::Object(map)))
}

fn per_page(page: &Page, config: &Config) -> Option<usize> {
    let n = match page.front.get("paginate")? {
        Value::Bool(true) => config.pagination.per_page,
        Value::Number(n) => n.as_u64()? as usize,
        Value::Object(map) => map
            .get("per_page")
            .and_then(Value::as_u64)
            .map_or(config.pagination.per_page, |n| n as usize),
        _ => return None,
    };
    Some(n.max(1))
}

fn paginated_url(base: &str, number: usize, config: &Config) -> String {
    if number == 1 {
        return base.to_string();
    }
    let suffix = config
        .pagination
        .permalink
        .replace(":num", &number.to_string());
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    )
}

fn xml_escape(s: &str) -> String {
    escape_text(s).replace('"', "&quot;")
}

fn feed(config: &Config, posts: &[Page]) -> String {
    let base = &config.url;
    let updated = posts
        .first()
        .and_then(|p| p.date)
        .map_or_else(|| Utc::now().to_rfc3339(), |d| d.to_rfc3339());
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(&format!(
        "<feed xmlns=\"http://www.w3.org/2005/Atom\" xml:base=\"{}/\">\n",
        xml_escape(base)
    ));
    xml.push_str(&format!("  <title>{}</title>\n", xml_escape(&config.title)));
    if !config.description.is_empty() {
        xml.push_str(&format!(
            "  <subtitle>{}</subtitle>\n",
            xml_escape(&config.description)
        ));
    }
    xml.push_str(&format!(
        "  <link href=\"{}/{}\" rel=\"self\" type=\"application/atom+xml\"/>\n",
        xml_escape(base),
        xml_escape(&config.feed.path)
    ));
    xml.push_str(&format!(
        "  <link href=\"{}/\" rel=\"alternate\" type=\"text/html\"/>\n",
        xml_escape(base)
    ));
    xml.push_str(&format!("  <id>{}/</id>\n", xml_escape(base)));
    xml.push_str(&format!("  <updated>{updated}</updated>\n"));
    if !config.author.is_empty() {
        xml.push_str(&format!(
            "  <author><name>{}</name></author>\n",
            xml_escape(&config.author)
        ));
    }
    for post in posts.iter().take(config.feed.limit) {
        let url = format!("{}{}", base, post.url);
        let date = post.date.map(|d| d.to_rfc3339()).unwrap_or_default();
        xml.push_str("  <entry>\n");
        xml.push_str(&format!(
            "    <title>{}</title>\n",
            xml_escape(post.title())
        ));
        xml.push_str(&format!(
            "    <link href=\"{}\" rel=\"alternate\" type=\"text/html\"/>\n",
            xml_escape(&url)
        ));
        xml.push_str(&format!("    <id>{}</id>\n", xml_escape(&url)));
        xml.push_str(&format!("    <published>{date}</published>\n"));
        xml.push_str(&format!("    <updated>{date}</updated>\n"));
        if let Some(Value::String(description)) = post.front.get("description") {
            xml.push_str(&format!(
                "    <summary>{}</summary>\n",
                xml_escape(description)
            ));
        }
        xml.push_str(&format!(
            "    <content type=\"html\">{}</content>\n",
            xml_escape(&post.content)
        ));
        xml.push_str("  </entry>\n");
    }
    xml.push_str("</feed>\n");
    xml
}

fn sitemap(config: &Config, rendered: &[Rendered]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    let mut entries: Vec<(&str, Option<String>)> = rendered
        .iter()
        .filter(|r| r.in_sitemap)
        .map(|r| {
            (
                r.page.url.as_str(),
                r.page.date.map(|d| d.format("%Y-%m-%d").to_string()),
            )
        })
        .collect();
    entries.sort();
    for (url, date) in entries {
        xml.push_str(&format!(
            "  <url><loc>{}{}</loc>",
            xml_escape(&config.url),
            xml_escape(url)
        ));
        if let Some(date) = date {
            xml.push_str(&format!("<lastmod>{date}</lastmod>"));
        }
        xml.push_str("</url>\n");
    }
    xml.push_str("</urlset>\n");
    xml
}

fn compile_sass(path: &Path, config: &Config, source: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path)?;
    // Tolerate (and ignore) Jekyll-style front matter.
    let body = match content::split_front_matter(&text) {
        Ok(Some((_, body))) => body.to_string(),
        _ => text,
    };
    let style = match config.sass.style.as_str() {
        "expanded" => grass::OutputStyle::Expanded,
        "compressed" => grass::OutputStyle::Compressed,
        other => bail!("unknown sass style `{other}` (use `compressed` or `expanded`)"),
    };
    let mut options = grass::Options::default()
        .style(style)
        .load_path(source.join(&config.sass_dir));
    if let Some(dir) = path.parent() {
        options = options.load_path(dir);
    }
    let syntax = if path.extension().is_some_and(|e| e == "sass") {
        grass::InputSyntax::Sass
    } else {
        grass::InputSyntax::Scss
    };
    grass::from_string(body, &options.input_syntax(syntax)).map_err(|e| anyhow!("{e}"))
}

pub fn build(options: &BuildOptions) -> Result<Report> {
    let started = Instant::now();
    let source = options
        .source
        .canonicalize()
        .with_context(|| format!("source directory {}", options.source.display()))?;
    let config = Config::load(&source)?;
    let out_dir = resolve_output(&source, &config, options.output.as_deref());
    std::fs::create_dir_all(&out_dir)?;
    let out_dir = out_dir.canonicalize()?;
    if source.starts_with(&out_dir) {
        bail!(
            "the output directory ({}) must not be the source directory or one of its parents",
            out_dir.display()
        );
    }
    let cache_dir = source.join(CACHE_DIR);

    let markdown = Arc::new(Markdown::new(&config, &source)?);
    let builder = Builder {
        config: &config,
        env: templates::environment(&config, &source, markdown.clone()),
        markdown: markdown.clone(),
    };
    let images = Images::new(&config.images, &source, &config.url);
    let output = Output::new(&out_dir, &cache_dir)?;

    let mut site = content::load(
        &config,
        &source,
        &out_dir,
        &LoadOptions {
            future: options.future,
        },
    )?;

    // Posts first, so that pages (and other posts' layouts) can use their
    // content and excerpts.
    let site_meta = site_value(&config, &site, &options.environment, &site.pages)?;
    let mut posts = std::mem::take(&mut site.posts);
    for post in &mut posts {
        builder
            .render_body(post, &site_meta, None)
            .with_context(|| format!("rendering {}", post.source))?;
    }
    site.posts = posts;
    let site_full = site_value(&config, &site, &options.environment, &site.pages)?;

    let mut rendered: Vec<Rendered> = Vec::new();
    for post in &site.posts {
        rendered.push(Rendered {
            page: post.clone(),
            paginator: None,
            in_sitemap: true,
        });
    }
    for page in &site.pages {
        let Some(per_page) = per_page(page, &config) else {
            let mut page = page.clone();
            builder
                .render_body(&mut page, &site_full, None)
                .with_context(|| format!("rendering {}", page.source))?;
            rendered.push(Rendered {
                page,
                paginator: None,
                in_sitemap: true,
            });
            continue;
        };
        let total_posts = site.posts.len();
        let total_pages = total_posts.div_ceil(per_page).max(1);
        let base = page.url.clone();
        for number in 1..=total_pages {
            let mut page = page.clone();
            page.url = paginated_url(&base, number, &config);
            page.output = url_to_output(&page.url);
            if number > 1 {
                let title = config
                    .pagination
                    .title
                    .replace(":title", page.title())
                    .replace(":num", &number.to_string());
                page.front.insert("title".into(), title.into());
            }
            let start = (number - 1) * per_page;
            let end = (start + per_page).min(total_posts);
            let neighbour = |n: usize| -> Value {
                if (1..=total_pages).contains(&n) && n != number {
                    json!(paginated_url(&base, n, &config))
                } else {
                    Value::Null
                }
            };
            let paginator = json!({
                "page": number,
                "per_page": per_page,
                "total_posts": total_posts,
                "total_pages": total_pages,
                "posts": site.posts[start..end].iter().map(Page::to_value).collect::<Vec<_>>(),
                "previous_page": if number > 1 { json!(number - 1) } else { Value::Null },
                "next_page": if number < total_pages { json!(number + 1) } else { Value::Null },
                "previous_page_path": neighbour(number.wrapping_sub(1)),
                "next_page_path": neighbour(number + 1),
                "first_page_path": paginated_url(&base, 1, &config),
                "last_page_path": paginated_url(&base, total_pages, &config),
                "pages": (1..=total_pages).map(|n| json!({
                    "number": n,
                    "url": paginated_url(&base, n, &config),
                    "is_current": n == number,
                })).collect::<Vec<_>>(),
            });
            builder
                .render_body(&mut page, &site_full, Some(&paginator))
                .with_context(|| format!("rendering {} (page {number})", page.source))?;
            rendered.push(Rendered {
                page,
                paginator: Some(paginator),
                in_sitemap: number == 1,
            });
        }
    }

    // Layouts, image rewriting, writing.
    for item in &mut rendered {
        let page = &item.page;
        let mut html = builder
            .apply_layout(item, &site_full)
            .with_context(|| format!("rendering {}", page.source))?;
        let is_html = page.output.ends_with(".html");
        if is_html {
            html = images.rewrite_html(&html, &page.url)?;
            if options.live_reload {
                let script = reload_script();
                match html.rfind("</body>") {
                    Some(at) => html.insert_str(at, &script),
                    None => html.push_str(&script),
                }
            }
        }
        item.in_sitemap &=
            is_html && page.flag("sitemap") != Some(false) && !page.output.ends_with("404.html");
        output
            .write(&page.output, html.as_bytes())
            .with_context(|| format!("writing {}", page.source))?;
    }

    for (path, rel) in &site.stylesheets {
        let css = compile_sass(path, &config, &source)
            .with_context(|| format!("compiling {}", path.display()))?;
        output.write(rel, css.as_bytes())?;
    }

    site.static_files
        .par_iter()
        .map(|file| output.copy(&file.path, &file.rel))
        .collect::<Result<()>>()?;

    if config.feed.enabled && !site.posts.is_empty() && !output.contains(&config.feed.path) {
        output.write(&config.feed.path, feed(&config, &site.posts).as_bytes())?;
    }
    if config.sitemap.enabled && !output.contains("sitemap.xml") {
        output.write("sitemap.xml", sitemap(&config, &rendered).as_bytes())?;
    }

    let stats = images.run(&output, &cache_dir)?;
    let removed = output.finish()?;

    Ok(Report {
        output: out_dir,
        pages: rendered.len(),
        files: output.file_count(),
        image_variants: stats.variants,
        images_encoded: stats.encoded,
        removed,
        elapsed: started.elapsed(),
        warnings: markdown.take_warnings(),
    })
}
