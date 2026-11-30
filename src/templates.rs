//! The template environment: Jinja-style templates (via MiniJinja) loaded
//! from the layouts and includes directories, plus site-specific filters.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use minijinja::value::{Kwargs, Value};
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior};

use crate::config::Config;
use crate::markdown::{Markdown, slugify};

fn parse_date(value: &Value) -> Result<DateTime<FixedOffset>, Error> {
    let text = value.as_str().unwrap_or_default();
    if text == "now" {
        return Ok(Utc::now().fixed_offset());
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
        return Ok(dt);
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return Ok(date.and_hms_opt(0, 0, 0).unwrap().and_utc().fixed_offset());
    }
    Err(Error::new(
        ErrorKind::InvalidOperation,
        format!("`{value}` is not a date"),
    ))
}

pub fn environment(
    config: &Config,
    source: &Path,
    markdown: Arc<Markdown>,
) -> Environment<'static> {
    let mut env = Environment::new();
    // Templates produce trusted HTML, as in most static site generators.
    // Use the `escape` filter for untrusted values.
    env.set_auto_escape_callback(|_| minijinja::AutoEscape::None);
    env.set_undefined_behavior(UndefinedBehavior::Chainable);
    // Block tags on their own line leave no blank line behind. Besides tidier
    // output, this keeps HTML from includes in one piece inside Markdown.
    env.set_syntax(
        minijinja::syntax::SyntaxConfig::builder()
            .trim_blocks(true)
            .lstrip_blocks(true)
            // An include's final newline stands in for the one trimmed
            // after the `{% include %}` tag.
            .keep_trailing_newline(true)
            .build()
            .expect("default delimiters are valid"),
    );

    let dirs: Vec<PathBuf> = vec![
        source.join(&config.layouts_dir),
        source.join(&config.includes_dir),
    ];
    env.set_loader(move |name| {
        if name.split(['/', '\\']).any(|part| part == "..") {
            return Ok(None);
        }
        for dir in &dirs {
            let path = dir.join(name);
            if path.is_file() {
                return std::fs::read_to_string(&path).map(Some).map_err(|err| {
                    Error::new(ErrorKind::InvalidOperation, "could not read template")
                        .with_source(err)
                });
            }
        }
        Ok(None)
    });

    // {{ page.date | date("%b %-d, %Y") }}
    env.add_filter(
        "date",
        |value: Value, format: Option<String>| -> Result<String, Error> {
            if value.is_undefined() || value.is_none() {
                return Ok(String::new());
            }
            let date = parse_date(&value)?;
            let format = format.as_deref().unwrap_or("%Y-%m-%d");
            let mut out = String::new();
            use std::fmt::Write;
            write!(out, "{}", date.format(format)).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("invalid date format `{format}`"),
                )
            })?;
            Ok(out)
        },
    );
    // ISO 8601 / RFC 3339, for <time> elements, feeds and meta tags.
    env.add_filter("iso_date", |value: Value| -> Result<String, Error> {
        if value.is_undefined() || value.is_none() {
            return Ok(String::new());
        }
        Ok(parse_date(&value)?.to_rfc3339())
    });

    let md = markdown.clone();
    env.add_filter("markdown", move |value: String| md.render_inline(&value));
    env.add_filter("slugify", |value: String| slugify(&value));

    let base = config.url.clone();
    env.add_filter("absolute_url", move |value: String| {
        if value.contains("://") {
            value
        } else {
            format!("{}/{}", base, value.trim_start_matches('/'))
        }
    });

    // {{ partial("figure.html", src="/a.png", caption="...") }} renders a
    // template with the given variables (plus `page` and `site`).
    env.add_function(
        "partial",
        |state: &State, name: String, kwargs: Kwargs| -> Result<Value, Error> {
            let mut context: BTreeMap<String, Value> = BTreeMap::new();
            for inherited in ["page", "site", "paginator"] {
                if let Some(value) = state.lookup(inherited) {
                    context.insert(inherited.to_string(), value);
                }
            }
            for key in kwargs.args() {
                context.insert(key.to_string(), kwargs.get::<Value>(key)?);
            }
            kwargs.assert_all_used()?;
            let rendered = state.env().get_template(&name)?.render(context)?;
            Ok(Value::from_safe_string(rendered))
        },
    );
    env
}

/// Formats a template error with its location and the offending line.
pub fn describe(err: &Error) -> String {
    let mut text = format!("{err:#}");
    let mut source = std::error::Error::source(err);
    while let Some(inner) = source {
        text.push_str(&format!("\ncaused by: {inner:#}"));
        source = inner.source();
    }
    text
}
