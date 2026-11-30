//! End-to-end test: builds a small site with the `rustle` binary and checks
//! the output.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("reading {rel}: {e}"))
}

fn site() -> PathBuf {
    let root = std::env::temp_dir().join(format!("rustle-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);

    write(
        &root,
        "rustle.toml",
        "title = \"Test Site\"\nurl = \"https://example.com/\"\ninclude = [\"_headers\"]\n\
         exclude = [\"secret.txt\"]\ntagline = \"hello\"\n\n[pagination]\nper_page = 2\n\n\
         [images]\nwidths = [100, 200]\n",
    );
    write(
        &root,
        "_layouts/base.html",
        "<html><head><title>{{ page.title }}</title>{% block head %}{% endblock %}</head>\n\
         <body>{% include \"nav.html\" %}\n{% block body %}{{ content }}{% endblock %}</body></html>\n",
    );
    write(
        &root,
        "_layouts/post.html",
        "{% extends \"base.html\" %}\n{% block head %}<meta name=\"kind\" content=\"post\">{% endblock %}\n\
         {% block body %}<article><time>{{ page.date | date(\"%d %b %Y\") }}</time>{{ content }}</article>{% endblock %}\n",
    );
    write(
        &root,
        "_includes/nav.html",
        "<nav>{% for item in site.data.nav %}<a href=\"{{ item.link }}\">{{ item.name }}</a>{% endfor %}</nav>\n",
    );
    write(
        &root,
        "_includes/figure.html",
        "<figure><img src=\"{{ src }}\"><figcaption>{{ caption | markdown }}</figcaption></figure>\n",
    );
    write(
        &root,
        "_data/nav.yml",
        "- name: Home\n  link: /\n- name: Blog\n  link: /blog/\n",
    );
    write(&root, "_sass/_colors.scss", "$accent: #ff0000;\n");
    write(
        &root,
        "assets/site.scss",
        "@use \"colors\";\nbody { a { color: colors.$accent; } }\n",
    );
    write(&root, "_headers", "/*\n  X-Test: 1\n");
    write(&root, "secret.txt", "do not publish\n");
    write(&root, "_drafts/hidden.txt", "hidden\n");
    write(
        &root,
        "static/plain.html",
        "<p>no front matter {{ untouched }}</p>\n",
    );

    for (i, name) in ["one", "two", "three"].iter().enumerate() {
        write(
            &root,
            &format!("_posts/2024-01-0{}-{name}.md", i + 1),
            &format!(
                "---\nlayout: post\ntitle: Post {name}\n---\nIntro for {name}.\n\n<!--more-->\n\nRest of {name}.\n"
            ),
        );
    }
    write(
        &root,
        "_posts/2024-02-01-features.md",
        "---\nlayout: post\ntitle: Features\n---\n\
         Site tagline: {{ site.tagline }}.\n\n\
         Inline $a^2$ math.\n\n\
         ```python\nprint(\"{{ not a variable }}\")\n```\n\n\
         ![A picture](/assets/pic.png)\nCaption text.\n{.caption}\n\n\
         {{ partial(\"figure.html\", src=\"/assets/pic.png\", caption=\"A *fine* figure\") }}\n\n\
         <div class=\"raw\"><b>inline html</b></div>\n\n\
         ![Spinning](https://example.com/assets/spin.gif)\n",
    );
    write(
        &root,
        "_posts/2999-01-01-future.md",
        "---\ntitle: From the future\n---\nNot yet.\n",
    );
    write(
        &root,
        "blog.html",
        "---\nlayout: base\ntitle: Blog\npaginate: true\n---\n\
         {% for post in paginator.posts %}<h2><a href=\"{{ post.url }}\">{{ post.title }}</a></h2>{{ post.excerpt }}{% endfor %}\n\
         <p>page {{ paginator.page }} of {{ paginator.total_pages }}</p>\n\
         {% if paginator.next_page_path %}<a class=\"next\" href=\"{{ paginator.next_page_path }}\">next</a>{% endif %}\n",
    );
    write(
        &root,
        "index.md",
        "---\nlayout: base\ntitle: Home\n---\n# Welcome\n",
    );

    // A 400x200 opaque PNG.
    let image = image::RgbImage::from_fn(400, 200, |x, y| image::Rgb([x as u8, y as u8, 128]));
    fs::create_dir_all(root.join("assets")).unwrap();
    image.save(root.join("assets/pic.png")).unwrap();

    // A two-frame animated GIF.
    let frames = [[255u8, 0, 0, 255], [0, 0, 255, 255]].map(|color| {
        image::Frame::from_parts(
            image::RgbaImage::from_pixel(64, 32, image::Rgba(color)),
            0,
            0,
            image::Delay::from_numer_denom_ms(200, 1),
        )
    });
    let gif = fs::File::create(root.join("assets/spin.gif")).unwrap();
    let mut encoder = image::codecs::gif::GifEncoder::new(gif);
    encoder
        .set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    encoder.encode_frames(frames).unwrap();
    drop(encoder);
    root
}

fn build(root: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_rustle"))
        .arg("build")
        .arg("--source")
        .arg(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn builds_a_site() {
    let root = site();
    let stdout = build(&root);
    let out = root.join("_site");

    // Posts: dated permalinks, layout inheritance, includes and data files.
    let post = read(&out, "2024/02/01/features/index.html");
    assert!(post.contains("<title>Features</title>"), "{post}");
    assert!(
        post.contains("<meta name=\"kind\" content=\"post\">"),
        "{post}"
    );
    assert!(
        post.contains("<nav><a href=\"/\">Home</a><a href=\"/blog/\">Blog</a></nav>"),
        "{post}"
    );
    assert!(post.contains("<time>01 Feb 2024</time>"), "{post}");
    assert!(post.contains("Site tagline: hello."), "{post}");

    // Math, code (not templated), attribute lists, partials, inline HTML.
    assert!(post.contains("<math"), "{post}");
    assert!(
        post.contains("not a variable") && post.contains("language-python"),
        "{post}"
    );
    assert!(post.contains("<p class=\"caption\">"), "{post}");
    assert!(
        post.contains("<figcaption>A <em>fine</em> figure</figcaption>"),
        "{post}"
    );
    assert!(
        post.contains("<div class=\"raw\"><b>inline html</b></div>"),
        "{post}"
    );

    // Images: WebP variants, srcset and intrinsic dimensions.
    assert!(
        post.contains("srcset=\"/assets/pic.100w.webp 100w, /assets/pic.200w.webp 200w\""),
        "{post}"
    );
    assert!(post.contains("width=\"400\" height=\"200\""), "{post}");
    for variant in ["assets/pic.100w.webp", "assets/pic.200w.webp"] {
        let bytes = fs::read(out.join(variant)).unwrap();
        assert_eq!(&bytes[..4], b"RIFF", "{variant}");
        assert_eq!(&bytes[8..12], b"WEBP", "{variant}");
    }
    let small = image::open(out.join("assets/pic.100w.webp")).unwrap();
    assert_eq!((small.width(), small.height()), (100, 50));
    assert!(
        out.join("assets/pic.png").exists(),
        "original is still published"
    );

    // Animated GIFs become animated WebPs, also when addressed by absolute URL.
    assert!(
        post.contains(
            "<img src=\"/assets/spin.64w.webp\" alt=\"Spinning\" width=\"64\" height=\"32\""
        ),
        "{post}"
    );
    let animation = fs::read(out.join("assets/spin.64w.webp")).unwrap();
    let chunks = |tag: &[u8]| animation.windows(4).filter(|w| *w == tag).count();
    assert_eq!(chunks(b"ANIM"), 1, "has an animation header");
    assert_eq!(chunks(b"ANMF"), 2, "has both frames");

    // Pagination: newest first, two per page, excerpts.
    let page1 = read(&out, "blog/index.html");
    let page2 = read(&out, "blog/page/2/index.html");
    assert!(page1.contains("page 1 of 2"), "{page1}");
    assert!(
        page1.contains("Post three") && page1.contains("Features"),
        "{page1}"
    );
    assert!(page1.contains("href=\"/blog/page/2/\""), "{page1}");
    assert!(
        page1.contains("<p>Intro for three.</p>") && !page1.contains("Rest of three"),
        "{page1}"
    );
    assert!(
        page2.contains("Post one") && page2.contains("Post two"),
        "{page2}"
    );
    assert!(page2.contains("<title>Blog - page 2</title>"), "{page2}");
    assert!(!out.join("blog/page/3/index.html").exists());

    // Future posts are skipped; hidden and excluded files are not published.
    assert!(!out.join("2999").exists());
    assert!(!out.join("secret.txt").exists());
    assert!(!out.join("_drafts").exists());
    assert!(!out.join("rustle.toml").exists());

    // Explicitly included files, verbatim static files, Sass.
    assert_eq!(read(&out, "_headers"), "/*\n  X-Test: 1\n");
    assert!(read(&out, "static/plain.html").contains("{{ untouched }}"));
    assert_eq!(read(&out, "assets/site.css").trim(), "body a{color:red}");

    // Feed and sitemap.
    let feed = read(&out, "feed.xml");
    assert!(feed.contains("<title>Features</title>"), "{feed}");
    assert!(
        feed.contains("https://example.com/2024/02/01/features/"),
        "{feed}"
    );
    let sitemap = read(&out, "sitemap.xml");
    assert!(
        sitemap.contains("<loc>https://example.com/blog/</loc>"),
        "{sitemap}"
    );
    assert!(!sitemap.contains("/blog/page/2/"), "{sitemap}");

    assert!(
        stdout.contains("3 image variants, 3 newly encoded"),
        "{stdout}"
    );

    // A second build reuses cached images and removes files whose source is gone.
    fs::remove_file(root.join("_posts/2024-01-01-one.md")).unwrap();
    let stdout = build(&root);
    assert!(stdout.contains("0 newly encoded"), "{stdout}");
    assert!(!out.join("2024/01/01/one/index.html").exists());
    assert!(out.join("2024/01/02/two/index.html").exists());

    fs::remove_dir_all(&root).unwrap();
}
