# rustle

A small static site generator for blogs, written in Rust. It was built to
replace Jekyll for [carlkolon.com](https://carlkolon.com) and does what that
site needs, natively and in one binary:

- Markdown posts and pages with YAML front matter and inline HTML
- Dated posts in `_posts/` (`YYYY-MM-DD-title.md`)
- Jinja-style templates with layout inheritance and includes
- Pagination
- LaTeX rendered at build time to MathML (no JavaScript or math CSS on the page)
- Syntax highlighting
- Sass
- Image optimization: responsive WebP variants with `srcset`
- Atom feed, sitemap, and a dev server that rebuilds on change

## Usage

```bash
cargo install --path .
```

```bash
rustle build
```

```bash
rustle serve
```

| Command | What it does |
| --- | --- |
| `rustle build` | Builds the site into `_site/`. |
| `rustle serve` | Builds, serves on `http://127.0.0.1:4000`, rebuilds on change (refresh the browser to see it). |
| `rustle clean` | Deletes the output directory and the build cache. |
| `rustle themes` | Lists the built-in syntax highlighting themes. |

Common options: `--source DIR` (default `.`), `--output DIR`, `--future`
(include posts dated in the future) and `--env NAME`. The environment is
available to templates as `site.environment`; it defaults to `production` for
`build` and `development` for `serve`, and can also be set with `RUSTLE_ENV`.

Builds are incremental where it matters: encoded images are cached in
`.rustle-cache/` (add it to `.gitignore`), unchanged files are not rewritten,
and files from a previous build whose source is gone are removed. rustle only
ever deletes output files it created itself.

## Site layout

```text
rustle.toml         configuration
_posts/             posts, named YYYY-MM-DD-title.md
_layouts/           layouts
_includes/          templates for {% include %} and partial()
_data/              YAML, JSON or TOML files, exposed as site.data.<name>
_sass/              Sass partials (load path for @use / @import)
index.md, blog.html, assets/...   everything else
```

How each file outside the special directories is treated:

- `.md`, `.html`, `.xml`, `.txt` and `.json` files that **start with front
  matter** are rendered. `about.md` becomes `/about/`, `index.md` becomes `/`,
  `404.html` stays `/404.html`; other extensions keep their path. Set
  `permalink:` in the front matter to override.
- `.scss` and `.sass` files are compiled to `.css`.
- Anything else is copied as is.
- Files and directories starting with `_` or `.` are skipped unless listed in
  `include`. Paths in `exclude` are skipped too.

## Front matter

```yaml
---
layout: post          # template in _layouts/, without .html. Omit for no layout.
title: My post
date: 2024-01-31      # posts take this from the file name by default
permalink: /custom/   # optional
published: false      # optional: leave the page out
paginate: true        # optional: see Pagination
excerpt_separator: <!--more-->
---
```

Any other keys are yours and are available as `page.<key>`.

## Templates

Templates use [MiniJinja](https://docs.rs/minijinja), which follows Jinja2
syntax. Layouts, includes, and the body of every page and post are templates.

A layout receives the rendered page as `content`. Layouts inherit from each
other with `extends` and `block`:

```jinja
{# _layouts/base.html #}
<!doctype html>
<html>
  <head>
    <title>{{ page.title }}</title>
    {% block head %}{% endblock %}
  </head>
  <body>
    {% include "nav.html" %}
    {% block body %}{{ content }}{% endblock %}
  </body>
</html>
```

```jinja
{# _layouts/post.html #}
{% extends "base.html" %}
{% block head %}<meta property="og:type" content="article">{% endblock %}
{% block body %}
  <h1>{{ page.title }}</h1>
  <time>{{ page.date | date("%d %b %Y") }}</time>
  <main>{{ content }}</main>
{% endblock %}
```

Variables:

| Variable | Contents |
| --- | --- |
| `page` | Front matter plus `url`, `date`, `slug`, `path`, `content`, `excerpt`. |
| `site` | `title`, `url`, `description`, `author`, `environment`, `time`, `posts` (newest first), `pages`, `data`, and any extra keys from `rustle.toml`. |
| `content` | In layouts: the rendered page body. |
| `paginator` | On paginated pages: see below. |

Besides MiniJinja's [built-in filters](https://docs.rs/minijinja/latest/minijinja/filters/index.html):

| Filter / function | Purpose |
| --- | --- |
| `date("%d %b %Y")` | Formats a date with [strftime](https://docs.rs/chrono/latest/chrono/format/strftime/index.html) codes. |
| `iso_date` | RFC 3339 timestamp, for `<time>` and meta tags. |
| `markdown` | Renders a string as Markdown. |
| `absolute_url` | Prefixes a path with the site URL. |
| `slugify` | `Hello, World!` to `hello-world`. |
| `partial("name.html", key=value, ...)` | Renders a template from `_includes/` with the given variables. |

Output is not auto-escaped (templates produce HTML); use `| escape` for
untrusted values. Block tags on their own line do not leave blank lines behind.

In Markdown files, fenced code blocks are never treated as template code, so
samples containing `{{ }}` or `{% %}` need no escaping. Elsewhere, wrap
literal template syntax in `{% raw %}...{% endraw %}`.

## Markdown

CommonMark with tables, footnotes, strikethrough and smart punctuation, plus:

- **Math.** `$x^2$` inline and `$$...$$` for display math, rendered to MathML
  by [math-core](https://github.com/tmke8/math-core). Write a literal dollar
  sign as `\$`. LaTeX that fails to parse produces a build warning. Define
  your own commands under `[math.macros]` in `rustle.toml`.
- **Code.** Fenced blocks with a language are highlighted with inline styles
  from the configured theme, wrapped in `<div class="highlight"><pre class="highlight">`.
- **Attributes.** `![alt](pic.png){width=300 .wide}` puts attributes on an
  image. A paragraph whose last line is `{.caption}` gets those attributes on
  its `<p>`. Supported forms: `.class`, `#id`, `key=value`, `key="value"`.
- **Headings** get an `id` from their text (`## Getting started` becomes
  `#getting-started`); `## Title {#custom}` sets one explicitly.
- **Tables without a header**: leave the header row's cells empty.
- **Footnotes** are collected at the end of the page with backlinks.
- **Excerpts.** `page.excerpt` is the content before the excerpt separator
  (`<!--more-->` by default), or the first paragraph if there is none.

## Pagination

Add `paginate: true` (or `paginate: { per_page: 10 }`) to a page's front
matter. The page is rendered once per group of posts: the first at its own
URL, the rest at `<url>/page/N/`.

```jinja
{% for post in paginator.posts %}
  <a href="{{ post.url }}">{{ post.title }}</a>
  {{ post.excerpt }}
{% endfor %}
{% if paginator.next_page_path %}<a href="{{ paginator.next_page_path }}">Older</a>{% endif %}
```

`paginator` has `page`, `per_page`, `total_posts`, `total_pages`, `posts`,
`previous_page`, `next_page`, `previous_page_path`, `next_page_path`,
`first_page_path`, `last_page_path` and `pages` (a list of
`{ number, url, is_current }`).

## Images

Every `<img>` in the final HTML (from Markdown, inline HTML or templates)
that points at a local PNG, JPEG, WebP or GIF file is optimized:

- WebP variants are generated at each configured width smaller than the
  image, plus the image's own width (capped at the largest configured width).
  Images are never upscaled. Variants are written next to the original as
  `name.800w.webp`.
- The tag gets `srcset` and `sizes`, `width` and `height` (if it has
  neither), and `loading="lazy"` (unless it sets `loading` or `fetchpriority`).
- A WebP source is used as is for its own width instead of being re-encoded.
- GIFs are converted to animated WebP at their own size, keeping frame
  timing and looping.

Left alone: remote images, SVGs, animated WebPs, images inside
`<picture>`, images that already have `srcset`, and images marked with a
`data-no-optimize` attribute. Originals are always copied to the output too,
so links and `og:image` tags pointing at them keep working.

## Configuration

`rustle.toml`, with the defaults shown. Everything is optional.

```toml
title = ""
url = ""                    # e.g. "https://example.com"
description = ""
author = ""

output = "_site"
exclude = []                # paths to skip; * and ** wildcards allowed
include = []                # _hidden or .dot paths to publish anyway
permalink = "/:year/:month/:day/:slug/"   # post URLs
excerpt_separator = "<!--more-->"

[pagination]
per_page = 10
permalink = "/page/:num/"
title = ":title - page :num"

[images]
enabled = true
widths = [480, 800, 1200, 1600]
quality = 80
sizes = "100vw"             # the sizes attribute; match it to your layout
lazy = true

[markdown]
smart_punctuation = true
heading_ids = true

[math.macros]                # custom LaTeX commands, e.g.
# RR = "\\mathbb{R}"         #   \RR
# abs = "\\left|#1\\right|"   #   \abs{x}

[highlight]
theme = "InspiredGitHub"    # see `rustle themes`, or a path to a .tmTheme file

[sass]
style = "compressed"        # or "expanded"

[feed]
enabled = true
path = "feed.xml"
limit = 20

[sitemap]
enabled = true
```

Other top-level keys are passed through to templates as `site.<key>`.
`node_modules`, `vendor` and `rustle.toml` are always excluded.

The feed and sitemap are skipped if the site provides its own file at the
same path. A page can opt out of the sitemap with `sitemap: false`.

## GitHub Actions

This repository is also a GitHub Action that installs rustle and builds a
site. Reference it by release tag; the tag picks the rustle version.

```yaml
steps:
  - uses: actions/checkout@v4
  - uses: cckolon/rustle-blog@v0.1.1
  # ...then publish the output directory with your host's own action.
```

It downloads the release binary and checks its checksum, restores the image
cache (`.rustle-cache/`) from the previous run, and runs `rustle build`.
Runners must be x86_64 Linux.

| Input | Default | Purpose |
| --- | --- | --- |
| `version` | the referenced tag | rustle release to use, e.g. `v0.1.1`. |
| `source` | `.` | Site source directory. |
| `output` | from `rustle.toml` | Output directory. |
| `environment` | `production` | Value of `site.environment`. |
| `cache` | `true` | Cache encoded images between runs. |

## Coming from Jekyll

rustle keeps Jekyll's directory names and URL scheme but is not a drop-in
replacement. The main differences:

| Jekyll | rustle |
| --- | --- |
| `_config.yml` | `rustle.toml` |
| Liquid: `{% include nav.html %}`, `{% assign x = 1 %}`, `{{ x \| append: "y" }}` | Jinja: `{% include "nav.html" %}`, `{% set x = 1 %}`, `{{ x ~ "y" }}` |
| `layout:` in a layout's front matter | `{% extends "parent.html" %}` and blocks |
| `{% include fig.html src="a.png" %}`, `include.src` | `{{ partial("fig.html", src="a.png") }}`, `src` |
| `{% highlight python %}...{% endhighlight %}` | fenced code blocks |
| `date_to_string`, `date_to_xmlschema`, `jsonify`, `markdownify` | `date("%d %b %Y")`, `iso_date`, `tojson`, `markdown` |
| `forloop.index`, `forloop.first` | `loop.index`, `loop.first` |
| `jekyll.environment` | `site.environment` |
| kramdown `{: .class}` | `{.class}` (the `{: .class}` spelling is accepted too) |
| kramdown `$$x$$` inline, `\\(x\\)` | `$x$` |
| `{::nomarkdown}` | not needed; write the HTML |
| `pagination: { enabled: true }` | `paginate: true` |

## Development

```bash
cargo test
```

Unit tests live next to the code; `tests/build_site.rs` builds a complete
small site with the binary and checks the output.

## Releasing

In the repository's **Actions** tab, choose **Release**, click **Run
workflow**, and pick `patch`, `minor` or `major`. The workflow:

1. increases the version in `Cargo.toml` and `Cargo.lock`;
2. runs the tests and builds a static Linux binary
   (`rustle-x86_64-unknown-linux-musl.tar.gz`);
3. commits the version change to `main`, tags it `vX.Y.Z`, and publishes a
   GitHub Release with the binary attached.

Nothing is pushed unless the tests and the build succeed. If the version in
`Cargo.toml` has never been released, that version is released as is and the
bump is skipped; this is how the first release (`v0.1.0`) is made.

The site's deploy workflow downloads rustle from these releases.

## License

[MIT](LICENSE)
