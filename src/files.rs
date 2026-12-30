use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::{Body, Bytes};
use axum::extract::{Multipart, Path as AxumPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use flate2::read::GzDecoder;
use futures_util::stream;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::mpsc;
use tokio_util::io::ReaderStream;

use crate::fs_safe::{
    parse_archive_entry_segments, parse_relative_segments, resolve_existing, resolve_nested_inside,
    resolve_target_in_existing_parent, validate_single_name, FsError,
};
use crate::scheduler::local_now;
use crate::zip_stream::{to_dos_datetime, StreamingZipWriter};
use crate::AppState;

const MAX_EDIT_SIZE_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
const STREAM_BUF_SIZE: usize = 64 * 1024; // 64 KiB streaming chunk buffer
const MAX_ARCHIVE_ENTRIES: usize = 100_000;

fn fs_err_response(err: FsError) -> Response {
    let status = match err {
        FsError::BadRequest(_) => StatusCode::BAD_REQUEST,
        FsError::Forbidden(_) => StatusCode::FORBIDDEN,
        FsError::NotFound(_) => StatusCode::NOT_FOUND,
        FsError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(serde_json::json!({ "error": err.message() }))).into_response()
}

pub const EXPLORER_ROOT_ID: &str = "_root";

async fn get_server_root(state: &AppState, server_id: &str) -> Result<PathBuf, Response> {
    let cfg = state.config.read().await;
    if server_id == EXPLORER_ROOT_ID {
        let root = PathBuf::from(&cfg.servers_root);
        if !root.exists() {
            if let Err(e) = std::fs::create_dir_all(&root) {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("Explorer-Wurzelordner konnte nicht erstellt werden: {}", e)
                    })),
                )
                    .into_response());
            }
        }
        return Ok(root);
    }
    let Some(srv) = cfg.servers.iter().find(|s| s.id == server_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
        )
            .into_response());
    };
    Ok(PathBuf::from(&srv.work_dir))
}

#[derive(Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    pub path: String,
}

#[derive(Deserialize)]
pub struct UploadQuery {
    #[serde(default)]
    pub path: String,
    /// Optional relative subdirectory path (e.g. "Engine/Binaries/Linux") created automatically inside `path`.
    #[serde(default)]
    pub subpath: String,
}

#[derive(Serialize)]
pub struct Breadcrumb {
    pub name: String,
    pub path: String,
}

#[derive(Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<u64>,
    pub editable: bool,
    pub extractable: bool,
}

#[derive(Serialize)]
pub struct ListDirResponse {
    pub root_dir: String,
    pub current_path: String,
    pub breadcrumbs: Vec<Breadcrumb>,
    pub entries: Vec<FileEntry>,
}

fn is_editable_file(name: &str, size: u64) -> bool {
    if size > MAX_EDIT_SIZE_BYTES {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let text_exts = [
        ".properties",
        ".ini",
        ".json",
        ".toml",
        ".yaml",
        ".yml",
        ".cfg",
        ".conf",
        ".config",
        ".txt",
        ".log",
        ".xml",
        ".env",
        ".sh",
        ".bat",
        ".cmd",
        ".md",
        ".csv",
        ".lua",
        ".py",
        ".js",
        ".css",
        ".html",
        ".mcmeta",
        ".list",
        ".ban",
    ];
    text_exts.iter().any(|ext| lower.ends_with(ext))
        || lower == "eula"
        || lower == "dockerfile"
        || lower == "makefile"
        || (!lower.contains('.') && size <= 256 * 1024)
}

fn is_extractable_archive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".zip") || lower.ends_with(".tar.gz") || lower.ends_with(".tgz")
}

pub async fn list_files(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let rel = query.path;
    let result = tokio::task::spawn_blocking(move || -> Result<ListDirResponse, FsError> {
        let (canon_root, target_dir, clean_rel) = resolve_existing(&root, &rel)?;
        if !target_dir.is_dir() {
            return Err(FsError::BadRequest("Pfad ist kein Ordner.".into()));
        }

        let mut entries = Vec::new();
        let rd = std::fs::read_dir(&target_dir)
            .map_err(|e| FsError::Io(format!("Ordner konnte nicht gelesen werden: {}", e)))?;

        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            let sym_meta = match std::fs::symlink_metadata(item.path()) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_symlink = sym_meta.file_type().is_symlink();
            // Hide symlinks pointing outside the server root
            if is_symlink {
                match std::fs::canonicalize(item.path()) {
                    Ok(c) if c.starts_with(&canon_root) => {}
                    _ => continue,
                }
            }

            let meta = std::fs::metadata(item.path()).unwrap_or(sym_meta);
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());

            let entry_rel = if clean_rel.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", clean_rel, name)
            };

            entries.push(FileEntry {
                editable: !is_dir && is_editable_file(&name, size),
                extractable: !is_dir && is_extractable_archive(&name),
                name,
                path: entry_rel,
                is_dir,
                is_symlink,
                size,
                modified,
            });
        }

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        let mut breadcrumbs = vec![Breadcrumb {
            name: "/".into(),
            path: String::new(),
        }];
        if !clean_rel.is_empty() {
            let mut acc = String::new();
            for part in clean_rel.split('/') {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(part);
                breadcrumbs.push(Breadcrumb {
                    name: part.to_string(),
                    path: acc.clone(),
                });
            }
        }

        Ok(ListDirResponse {
            root_dir: canon_root.to_string_lossy().to_string(),
            current_path: clean_rel,
            breadcrumbs,
            entries,
        })
    })
    .await;

    match result {
        Ok(Ok(data)) => Json(data).into_response(),
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

/// True streaming multipart upload: streams every chunk directly to disk via a 64 KiB BufWriter.
/// Files are NEVER buffered into memory. Supports optional nested `subpath` for recursive folder uploads.
pub async fn upload_files(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<UploadQuery>,
    mut multipart: Multipart,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let parent_rel = query.path;
    let subpath = query.subpath;
    let (canon_root, dest_dir, effective_parent_rel) = match tokio::task::spawn_blocking({
        let root = root.clone();
        let parent_rel = parent_rel.clone();
        let subpath = subpath.clone();
        move || -> Result<(PathBuf, PathBuf, String), FsError> {
            let (canon_root, base_dir, clean_base) = resolve_existing(&root, &parent_rel)?;
            if !base_dir.is_dir() {
                return Err(FsError::BadRequest("Ziel ist kein Ordner.".into()));
            }
            let sub_segs = parse_relative_segments(&subpath)?;
            if sub_segs.is_empty() {
                return Ok((canon_root, base_dir, clean_base));
            }
            let nested = resolve_nested_inside(&canon_root, &base_dir, &sub_segs)?;
            std::fs::create_dir_all(&nested).map_err(|e| {
                FsError::Io(format!("Unterordner konnte nicht erstellt werden: {}", e))
            })?;
            let canon_nested = std::fs::canonicalize(&nested).map_err(|e| {
                FsError::Io(format!("Pfadprüfung fehlgeschlagen: {}", e))
            })?;
            if !canon_nested.starts_with(&canon_root) || !canon_nested.is_dir() {
                return Err(FsError::Forbidden(
                    "Ziel-Unterordner verlässt das Server-Verzeichnis.".into(),
                ));
            }
            let combined = if clean_base.is_empty() {
                sub_segs.join("/")
            } else {
                format!("{}/{}", clean_base, sub_segs.join("/"))
            };
            Ok((canon_root, canon_nested, combined))
        }
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return fs_err_response(e),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
            )
                .into_response();
        }
    };

    let _ = (canon_root, dest_dir);
    let mut uploaded: Vec<serde_json::Value> = Vec::new();

    loop {
        let next = multipart.next_field().await;
        let mut field = match next {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("Upload-Stream-Fehler: {}", e) })),
                )
                    .into_response();
            }
        };

        let raw_filename = match field.file_name() {
            Some(name) if !name.trim().is_empty() => name.to_string(),
            _ => continue,
        };

        // Strip any client-side path prefixes (e.g. from older browsers) and strictly validate filename
        let base_name = raw_filename
            .rsplit(&['/', '\\'][..])
            .next()
            .unwrap_or(&raw_filename)
            .to_string();

        let dest_path = match tokio::task::spawn_blocking({
            let root = root.clone();
            let effective_parent_rel = effective_parent_rel.clone();
            let base_name = base_name.clone();
            move || resolve_target_in_existing_parent(&root, &effective_parent_rel, &base_name)
        })
        .await
        {
            Ok(Ok((_, dest, _))) => dest,
            Ok(Err(e)) => return fs_err_response(e),
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
                )
                    .into_response();
            }
        };

        let file = match tokio::fs::File::create(&dest_path).await {
            Ok(f) => f,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("Datei '{}' konnte nicht erstellt werden: {}", base_name, e)
                    })),
                )
                    .into_response();
            }
        };

        let mut writer = BufWriter::with_capacity(STREAM_BUF_SIZE, file);
        let mut total_bytes: u64 = 0;

        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = writer.write_all(&chunk).await {
                        let _ = tokio::fs::remove_file(&dest_path).await;
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({
                                "error": format!("Schreibfehler bei '{}': {}", base_name, e)
                            })),
                        )
                            .into_response();
                    }
                    total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&dest_path).await;
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": format!("Upload abgebrochen bei '{}': {}", base_name, e)
                        })),
                    )
                        .into_response();
                }
            }
        }

        if let Err(e) = writer.flush().await {
            let _ = tokio::fs::remove_file(&dest_path).await;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("Datei '{}' konnte nicht abgeschlossen werden: {}", base_name, e)
                })),
            )
                .into_response();
        }

        uploaded.push(serde_json::json!({
            "name": base_name,
            "size": total_bytes
        }));
    }

    Json(serde_json::json!({ "uploaded": uploaded })).into_response()
}

/// Streaming file download via ReaderStream (64 KiB chunks).
pub async fn download_file(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let (_, target, _) = match tokio::task::spawn_blocking(move || resolve_existing(&root, &query.path))
        .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return fs_err_response(e),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
            )
                .into_response();
        }
    };

    if !target.is_file() {
        return fs_err_response(FsError::BadRequest(
            "Nur reguläre Dateien können heruntergeladen werden.".into(),
        ));
    }

    let file = match tokio::fs::File::open(&target).await {
        Ok(f) => f,
        Err(e) => {
            return fs_err_response(FsError::Io(format!(
                "Datei konnte nicht geöffnet werden: {}",
                e
            )));
        }
    };

    let size = file.metadata().await.map(|m| m.len()).ok();
    let filename = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .replace('"', "_");
    let mime = mime_guess::from_path(&target).first_or_octet_stream();
    let stream = ReaderStream::with_capacity(file, STREAM_BUF_SIZE);
    let body = Body::from_stream(stream);

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", filename),
        );
    if let Some(len) = size {
        builder = builder.header(header::CONTENT_LENGTH, len.to_string());
    }

    builder.body(body).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Sync `Write` adapter that streams 64 KiB chunks into a bounded Tokio `mpsc` channel
/// with backpressure, keeping RAM usage flat (~512 KiB) even for multi-gigabyte folder backups.
struct ChannelWriter {
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    fn new(tx: mpsc::Sender<Result<Bytes, std::io::Error>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(STREAM_BUF_SIZE),
        }
    }

    fn flush_buf(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(
            &mut self.buf,
            Vec::with_capacity(STREAM_BUF_SIZE),
        ));
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client disconnected"))
    }
}

impl std::io::Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut offset = 0;
        while offset < data.len() {
            let space = STREAM_BUF_SIZE.saturating_sub(self.buf.len());
            let take = space.min(data.len() - offset);
            self.buf.extend_from_slice(&data[offset..offset + take]);
            offset += take;
            if self.buf.len() >= STREAM_BUF_SIZE {
                self.flush_buf()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buf()
    }
}

/// Streams a directory recursively as a `.tar.gz` archive directly to the HTTP response
/// without creating temporary files or buffering the archive in RAM.
pub async fn download_dir(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let (canon_root, target_dir, clean_rel) = match tokio::task::spawn_blocking(move || {
        resolve_existing(&root, &query.path)
    })
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return fs_err_response(e),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
            )
                .into_response();
        }
    };

    if !target_dir.is_dir() {
        return fs_err_response(FsError::BadRequest(
            "Ziel ist kein Ordner.".into(),
        ));
    }

    let raw_folder = if clean_rel.is_empty() {
        target_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("backup")
            .to_string()
    } else {
        clean_rel
            .rsplit('/')
            .next()
            .unwrap_or("backup")
            .to_string()
    };
    let safe_folder: String = raw_folder
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let folder_prefix = if safe_folder.is_empty() {
        "backup".to_string()
    } else {
        safe_folder
    };

    let now = local_now();
    let (dos_time, dos_date) = to_dos_datetime(now.year, now.month, now.day, now.hour, now.minute);
    let filename = format!(
        "{}_backup_{:04}{:02}{:02}-{:02}{:02}.zip",
        folder_prefix, now.year, now.month, now.day, now.hour, now.minute
    );

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);

    tokio::task::spawn_blocking(move || {
        let writer = ChannelWriter::new(tx.clone());
        let mut zip = StreamingZipWriter::new(writer);

        if let Err(e) = append_dir_to_zip(&mut zip, &canon_root, &target_dir, "", dos_time, dos_date) {
            let _ = tx.blocking_send(Err(e));
            return;
        }
        if let Err(e) = zip.finish() {
            let _ = tx.blocking_send(Err(e));
        }
    });

    let body_stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", filename),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn append_dir_to_zip<W: std::io::Write>(
    zip: &mut StreamingZipWriter<W>,
    canon_root: &Path,
    abs_dir: &Path,
    rel_prefix: &str,
    dos_time: u16,
    dos_date: u16,
) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(abs_dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };

    let mut list: Vec<std::fs::DirEntry> = entries.flatten().collect();
    list.sort_by_key(|e| e.file_name());

    for entry in list {
        let path = entry.path();
        let sym_meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let ft = sym_meta.file_type();
        // Skip symlinks and special devices (sockets/FIFOs) for safety
        if ft.is_symlink() || (!ft.is_file() && !ft.is_dir()) {
            continue;
        }

        let canon = match std::fs::canonicalize(&path) {
            Ok(c) if c.starts_with(canon_root) => c,
            _ => continue,
        };

        let name = entry.file_name().to_string_lossy().to_string();
        let archive_rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{}/{}", rel_prefix, name)
        };

        if ft.is_dir() {
            zip.add_directory(&archive_rel, dos_time, dos_date)?;
            append_dir_to_zip(zip, canon_root, &canon, &archive_rel, dos_time, dos_date)?;
        } else if ft.is_file() {
            if let Ok(mut f) = std::fs::File::open(&canon) {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                if let Err(e) = zip.add_file(&archive_rel, &mut f, len, dos_time, dos_date) {
                    if e.kind() == std::io::ErrorKind::BrokenPipe {
                        return Err(e);
                    }
                    // Skip files that disappeared/rotated mid-backup
                }
            }
        }
    }
    Ok(())
}

pub async fn read_file_content(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, FsError> {
        let (_, target, clean_rel) = resolve_existing(&root, &query.path)?;
        if !target.is_file() {
            return Err(FsError::BadRequest("Ziel ist keine Datei.".into()));
        }
        let meta = std::fs::metadata(&target)
            .map_err(|e| FsError::Io(format!("Metadaten-Fehler: {}", e)))?;
        if meta.len() > MAX_EDIT_SIZE_BYTES {
            return Err(FsError::BadRequest(format!(
                "Datei ist zu groß für den Browser-Editor (Max. {} MiB).",
                MAX_EDIT_SIZE_BYTES / (1024 * 1024)
            )));
        }
        let bytes = std::fs::read(&target)
            .map_err(|e| FsError::Io(format!("Datei konnte nicht gelesen werden: {}", e)))?;
        let content = String::from_utf8(bytes).map_err(|_| {
            FsError::BadRequest(
                "Datei ist keine gültige UTF-8-Textdatei (Binärdatei?).".into(),
            )
        })?;
        Ok(serde_json::json!({
            "path": clean_rel,
            "size": meta.len(),
            "content": content
        }))
    })
    .await;

    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SaveContentRequest {
    pub path: String,
    pub content: String,
}

pub async fn write_file_content(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<SaveContentRequest>,
) -> Response {
    if payload.content.len() as u64 > MAX_EDIT_SIZE_BYTES * 2 {
        return fs_err_response(FsError::BadRequest("Dateiinhalt ist zu groß.".into()));
    }

    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<(), FsError> {
        let (parent_rel, file_name) = split_parent_and_name(&payload.path)?;
        let (_, target, _) = resolve_target_in_existing_parent(&root, parent_rel, file_name)?;
        if target.is_dir() {
            return Err(FsError::BadRequest(
                "Kann Ordner nicht als Datei speichern.".into(),
            ));
        }
        std::fs::write(&target, payload.content.as_bytes())
            .map_err(|e| FsError::Io(format!("Speichern fehlgeschlagen: {}", e)))?;
        Ok(())
    })
    .await;

    match res {
        Ok(Ok(())) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct CreateItemRequest {
    #[serde(default)]
    pub path: String,
    pub name: String,
}

pub async fn create_dir(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<CreateItemRequest>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<String, FsError> {
        let (_, target, clean_rel) =
            resolve_target_in_existing_parent(&root, &payload.path, &payload.name)?;
        if target.exists() {
            return Err(FsError::BadRequest(
                "Eine Datei oder ein Ordner mit diesem Namen existiert bereits.".into(),
            ));
        }
        std::fs::create_dir(&target)
            .map_err(|e| FsError::Io(format!("Ordner konnte nicht erstellt werden: {}", e)))?;
        Ok(clean_rel)
    })
    .await;

    match res {
        Ok(Ok(rel)) => Json(serde_json::json!({ "ok": true, "path": rel })).into_response(),
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

pub async fn create_file(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<CreateItemRequest>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<String, FsError> {
        let (_, target, clean_rel) =
            resolve_target_in_existing_parent(&root, &payload.path, &payload.name)?;
        if target.exists() {
            return Err(FsError::BadRequest(
                "Eine Datei oder ein Ordner mit diesem Namen existiert bereits.".into(),
            ));
        }
        std::fs::File::create(&target)
            .map_err(|e| FsError::Io(format!("Datei konnte nicht erstellt werden: {}", e)))?;
        Ok(clean_rel)
    })
    .await;

    match res {
        Ok(Ok(rel)) => Json(serde_json::json!({ "ok": true, "path": rel })).into_response(),
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct RenameRequest {
    pub path: String,
    pub new_name: String,
}

pub async fn rename_item(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<RenameRequest>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<String, FsError> {
        let (canon_root, src_path, clean_src) = resolve_existing(&root, &payload.path)?;
        if src_path == canon_root {
            return Err(FsError::Forbidden(
                "Das Wurzelverzeichnis kann nicht umbenannt werden.".into(),
            ));
        }
        let valid_new = validate_single_name(&payload.new_name)?;
        let (parent_rel, _) = split_parent_and_name(&clean_src)?;
        let (_, dest_path, clean_dest) =
            resolve_target_in_existing_parent(&root, parent_rel, valid_new)?;
        if dest_path.exists() {
            return Err(FsError::BadRequest(
                "Ein Element mit dem neuen Namen existiert bereits.".into(),
            ));
        }
        std::fs::rename(&src_path, &dest_path)
            .map_err(|e| FsError::Io(format!("Umbenennen fehlgeschlagen: {}", e)))?;
        Ok(clean_dest)
    })
    .await;

    match res {
        Ok(Ok(new_path)) => {
            Json(serde_json::json!({ "ok": true, "path": new_path })).into_response()
        }
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

pub async fn delete_item(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<(), FsError> {
        let (canon_root, target, _) = resolve_existing(&root, &query.path)?;
        if target == canon_root {
            return Err(FsError::Forbidden(
                "Das Server-Wurzelverzeichnis darf nicht gelöscht werden.".into(),
            ));
        }
        let sym_meta = std::fs::symlink_metadata(&target)
            .map_err(|e| FsError::Io(format!("Metadaten-Fehler: {}", e)))?;
        if sym_meta.file_type().is_symlink() || sym_meta.is_file() {
            std::fs::remove_file(&target)
                .map_err(|e| FsError::Io(format!("Datei konnte nicht gelöscht werden: {}", e)))?;
        } else if sym_meta.is_dir() {
            std::fs::remove_dir_all(&target)
                .map_err(|e| FsError::Io(format!("Ordner konnte nicht gelöscht werden: {}", e)))?;
        }
        Ok(())
    })
    .await;

    match res {
        Ok(Ok(())) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct ExtractRequest {
    pub path: String,
}

pub async fn extract_archive(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<ExtractRequest>,
) -> Response {
    let root = match get_server_root(&state, &server_id).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let res = tokio::task::spawn_blocking(move || -> Result<usize, FsError> {
        let (canon_root, archive_path, _) = resolve_existing(&root, &payload.path)?;
        if !archive_path.is_file() {
            return Err(FsError::BadRequest("Archiv ist keine reguläre Datei.".into()));
        }
        let dest_dir = archive_path
            .parent()
            .ok_or_else(|| FsError::BadRequest("Ungültiger Archivpfad.".into()))?
            .to_path_buf();

        let lower = archive_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if lower.ends_with(".zip") {
            extract_zip(&canon_root, &archive_path, &dest_dir)
        } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            extract_tar_gz(&canon_root, &archive_path, &dest_dir)
        } else {
            Err(FsError::BadRequest(
                "Nur .zip, .tar.gz und .tgz Archive werden unterstützt.".into(),
            ))
        }
    })
    .await;

    match res {
        Ok(Ok(count)) => {
            Json(serde_json::json!({ "ok": true, "extracted_entries": count })).into_response()
        }
        Ok(Err(e)) => fs_err_response(e),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
        )
            .into_response(),
    }
}

fn extract_zip(canon_root: &Path, archive_path: &Path, dest_dir: &Path) -> Result<usize, FsError> {
    let file = std::fs::File::open(archive_path)
        .map_err(|e| FsError::Io(format!("ZIP konnte nicht geöffnet werden: {}", e)))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| FsError::BadRequest(format!("Ungültiges ZIP-Archiv: {}", e)))?;

    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(FsError::BadRequest(
            "Archiv enthält zu viele Einträge.".into(),
        ));
    }

    let mut extracted = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| FsError::Io(format!("ZIP-Eintrag fehlerhaft: {}", e)))?;

        // Reject symlinks stored in ZIP
        if entry.is_symlink() {
            continue;
        }

        let Some(enclosed) = entry.enclosed_name() else {
            return Err(FsError::Forbidden(
                "Unsicherer Pfad im ZIP-Archiv blockiert (Zip-Slip).".into(),
            ));
        };
        let segments = parse_archive_entry_segments(&enclosed)?;
        if segments.is_empty() {
            continue;
        }

        let out_path = resolve_nested_inside(canon_root, dest_dir, &segments)?;
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| FsError::Io(format!("Ordner konnte nicht erstellt werden: {}", e)))?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    FsError::Io(format!("Elternordner konnte nicht erstellt werden: {}", e))
                })?;
            }
            let mut out_file = std::fs::File::create(&out_path)
                .map_err(|e| FsError::Io(format!("Datei konnte nicht entpackt werden: {}", e)))?;
            std::io::copy(&mut entry, &mut out_file)
                .map_err(|e| FsError::Io(format!("Entpackfehler: {}", e)))?;
        }
        extracted += 1;
    }

    Ok(extracted)
}

fn extract_tar_gz(
    canon_root: &Path,
    archive_path: &Path,
    dest_dir: &Path,
) -> Result<usize, FsError> {
    let file = std::fs::File::open(archive_path)
        .map_err(|e| FsError::Io(format!("tar.gz konnte nicht geöffnet werden: {}", e)))?;
    let gz = GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);

    let entries = archive
        .entries()
        .map_err(|e| FsError::BadRequest(format!("Ungültiges tar.gz-Archiv: {}", e)))?;

    let mut extracted = 0usize;
    for entry_res in entries {
        if extracted >= MAX_ARCHIVE_ENTRIES {
            return Err(FsError::BadRequest(
                "Archiv enthält zu viele Einträge.".into(),
            ));
        }

        let mut entry = entry_res
            .map_err(|e| FsError::Io(format!("tar-Eintrag fehlerhaft: {}", e)))?;
        let entry_type = entry.header().entry_type();

        // Only allow regular files and directories (block symlinks, hardlinks, device nodes)
        if !entry_type.is_file() && !entry_type.is_dir() {
            continue;
        }

        let path = entry
            .path()
            .map_err(|e| FsError::BadRequest(format!("Ungültiger tar-Pfad: {}", e)))?
            .into_owned();
        let segments = parse_archive_entry_segments(&path)?;
        if segments.is_empty() {
            continue;
        }

        let out_path = resolve_nested_inside(canon_root, dest_dir, &segments)?;
        if entry_type.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| FsError::Io(format!("Ordner konnte nicht erstellt werden: {}", e)))?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    FsError::Io(format!("Elternordner konnte nicht erstellt werden: {}", e))
                })?;
            }
            let mut out_file = std::fs::File::create(&out_path)
                .map_err(|e| FsError::Io(format!("Datei konnte nicht entpackt werden: {}", e)))?;
            std::io::copy(&mut entry, &mut out_file)
                .map_err(|e| FsError::Io(format!("Entpackfehler: {}", e)))?;
        }
        extracted += 1;
    }

    Ok(extracted)
}

fn split_parent_and_name(rel: &str) -> Result<(&str, &str), FsError> {
    let trimmed = rel.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err(FsError::BadRequest("Dateipfad darf nicht leer sein.".into()));
    }
    match trimmed.rsplit_once('/') {
        Some((parent, name)) => Ok((parent, name)),
        None => Ok(("", trimmed)),
    }
}
