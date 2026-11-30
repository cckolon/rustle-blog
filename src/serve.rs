//! Development server: serves the output directory and rebuilds when the
//! source changes. Pages poll a version endpoint and reload after a rebuild.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use notify_debouncer_mini::notify::RecursiveMode;
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, new_debouncer};
use tiny_http::{Header, Response, Server};

use crate::build::{self, BuildOptions, RELOAD_PATH};
use crate::config::CACHE_DIR;

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" | "webmanifest" => "application/json",
        "xml" => "application/xml",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = input.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Maps a request path to a file in the output directory.
fn resolve(root: &Path, url: &str) -> Option<PathBuf> {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let decoded = percent_decode(path);
    let mut file = root.to_path_buf();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => file.push(part),
        }
    }
    if file.is_dir() {
        file.push("index.html");
    }
    file.is_file().then_some(file)
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header is valid")
}

fn report(result: &Result<build::Report>) {
    match result {
        Ok(report) => {
            for warning in &report.warnings {
                eprintln!("warning: {warning}");
            }
            println!(
                "built {} pages, {} files in {:.2?}",
                report.pages, report.files, report.elapsed
            );
        }
        Err(err) => eprintln!("build failed: {err:#}"),
    }
}

pub fn serve(options: BuildOptions, host: &str, port: u16) -> Result<()> {
    let first = build::build(&options);
    report(&first);
    let out_dir = first?.output;
    let source = options.source.canonicalize()?;

    let version = Arc::new(AtomicU64::new(1));
    let watcher_version = version.clone();
    let watched_out = out_dir.clone();
    let watched_source = source.clone();
    let mut debouncer = new_debouncer(
        Duration::from_millis(200),
        move |events: DebounceEventResult| {
            let relevant = match events {
                Ok(DebouncedEventBatch::Events(events)) => events.iter().any(|event| {
                    let path = &event.path;
                    !path.starts_with(&watched_out)
                        && !path.starts_with(watched_source.join(CACHE_DIR))
                        && !path.starts_with(watched_source.join(".git"))
                }),
                // Events were dropped; assume something changed.
                Ok(_) => true,
                Err(_) => false,
            };
            if relevant {
                report(&build::build(&options));
                watcher_version.fetch_add(1, Ordering::SeqCst);
            }
        },
    )
    .context("starting the file watcher")?;
    debouncer
        .watcher()
        .watch(&source, RecursiveMode::Recursive)
        .with_context(|| format!("watching {}", source.display()))?;

    let server = Server::http((host, port)).map_err(|e| anyhow!("binding {host}:{port}: {e}"))?;
    println!(
        "serving {} at http://{host}:{port}/ (Ctrl-C to stop)",
        out_dir.display()
    );

    for request in server.incoming_requests() {
        let url = request.url().to_string();
        let response = if url.starts_with(RELOAD_PATH) {
            Response::from_string(version.load(Ordering::SeqCst).to_string())
                .with_header(header("Cache-Control", "no-store"))
                .boxed()
        } else {
            match resolve(&out_dir, &url) {
                Some(file) => match fs::read(&file) {
                    Ok(bytes) => Response::from_data(bytes)
                        .with_header(header("Content-Type", content_type(&file)))
                        .with_header(header("Cache-Control", "no-store"))
                        .boxed(),
                    Err(_) => Response::from_string("read error")
                        .with_status_code(500)
                        .boxed(),
                },
                None => {
                    let body = fs::read(out_dir.join("404.html"))
                        .unwrap_or_else(|_| b"<h1>404 Not Found</h1>".to_vec());
                    Response::from_data(body)
                        .with_status_code(404)
                        .with_header(header("Content-Type", "text/html; charset=utf-8"))
                        .boxed()
                }
            }
        };
        // A client hanging up mid-response is not worth reporting.
        let _ = request.respond(response);
    }
    Ok(())
}
