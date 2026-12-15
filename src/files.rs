use axum::body::Body;
use axum::extract::Multipart;
use axum::extract::multipart::MultipartError;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

#[derive(Debug, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub modified: u64,
}

pub fn ensure_shared_dir(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create shared_dir {}: {e}", dir.display()))?;
    std::fs::canonicalize(dir)
        .map_err(|e| format!("failed to canonicalize shared_dir {}: {e}", dir.display()))
}

/// Strictly validate a single-segment filename (blocks traversal, separators, NULs, hidden dotfiles).
pub fn sanitize_filename(raw: &str) -> Result<String, StatusCode> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if trimmed.len() > 200 {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(trimmed.to_string())
}

async fn resolve_existing_child(root: &Path, raw_name: &str) -> Result<PathBuf, StatusCode> {
    let safe = sanitize_filename(raw_name)?;
    let candidate = root.join(&safe);
    let canon_root = fs::canonicalize(root)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let canon_child = fs::canonicalize(&candidate)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !canon_child.starts_with(&canon_root) || canon_child == canon_root {
        return Err(StatusCode::FORBIDDEN);
    }
    let meta = fs::metadata(&canon_child)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !meta.is_file() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(canon_child)
}

pub async fn list_files(root: &Path) -> Result<Vec<FileEntry>, StatusCode> {
    let mut rd = fs::read_dir(root)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut entries = Vec::new();
    while let Some(item) = rd
        .next_entry()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        let Ok(meta) = item.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(FileEntry {
            name,
            size: meta.len(),
            modified,
        });
    }
    entries.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

/// The route's body limit trips before our per-file counter, so surface it as 413;
/// every other multipart failure stays a plain 400 (never leak 5xx for client input).
fn multipart_status(err: &MultipartError) -> StatusCode {
    if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::BAD_REQUEST
    }
}

pub async fn upload_multipart(
    root: &Path,
    mut multipart: Multipart,
    max_bytes: usize,
) -> Result<Vec<FileEntry>, StatusCode> {
    let mut saved = Vec::new();
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| multipart_status(&e))?
    {
        let raw_name = field
            .file_name()
            .map(ToString::to_string)
            .unwrap_or_else(|| "upload.bin".to_string());
        // Extract basename if a browser sent a client path, then sanitize strictly.
        let base = raw_name.rsplit(['/', '\\']).next().unwrap_or(&raw_name);
        let safe_name = sanitize_filename(base)?;

        let final_path = unique_dest_path(root, &safe_name).await;
        let mut nonce = [0u8; 4];
        let _ = getrandom::getrandom(&mut nonce);
        let tmp_name = format!(
            ".uploading-{:02x}{:02x}{:02x}{:02x}-{safe_name}",
            nonce[0], nonce[1], nonce[2], nonce[3]
        );
        let tmp_path = root.join(tmp_name);

        let mut file = fs::File::create(&tmp_path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut written: usize = 0;

        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    written = written.saturating_add(chunk.len());
                    if written > max_bytes {
                        drop(file);
                        let _ = fs::remove_file(&tmp_path).await;
                        return Err(StatusCode::PAYLOAD_TOO_LARGE);
                    }
                    if file.write_all(&chunk).await.is_err() {
                        drop(file);
                        let _ = fs::remove_file(&tmp_path).await;
                        return Err(StatusCode::INTERNAL_SERVER_ERROR);
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    drop(file);
                    let _ = fs::remove_file(&tmp_path).await;
                    return Err(multipart_status(&e));
                }
            }
        }

        file.flush()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        drop(file);

        if fs::rename(&tmp_path, &final_path).await.is_err() {
            let _ = fs::remove_file(&tmp_path).await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }

        let meta = fs::metadata(&final_path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let final_name = final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&safe_name)
            .to_string();
        saved.push(FileEntry {
            name: final_name,
            size: meta.len(),
            modified,
        });
    }

    if saved.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(saved)
}

async fn unique_dest_path(root: &Path, safe_name: &str) -> PathBuf {
    let direct = root.join(safe_name);
    if !fs::try_exists(&direct).await.unwrap_or(false) {
        return direct;
    }
    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (safe_name, None),
    };
    for idx in 1..=999 {
        let candidate_name = match ext {
            Some(e) => format!("{stem}-{idx}.{e}"),
            None => format!("{stem}-{idx}"),
        };
        let candidate = root.join(candidate_name);
        if !fs::try_exists(&candidate).await.unwrap_or(false) {
            return candidate;
        }
    }
    direct
}

pub async fn download_file(root: &Path, raw_name: &str) -> Result<Response, StatusCode> {
    let path = resolve_existing_child(root, raw_name).await?;
    let file = fs::File::open(&path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let size = file
        .metadata()
        .await
        .map(|m| m.len())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let stream = ReaderStream::new(file);

    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin");
    let safe_hdr_name = filename.replace('"', "_");
    let disp = format!("attachment; filename=\"{safe_hdr_name}\"");

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    hdrs.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(len_val) = HeaderValue::from_str(&size.to_string()) {
        hdrs.insert(header::CONTENT_LENGTH, len_val);
    }
    if let Ok(val) = HeaderValue::from_str(&disp) {
        hdrs.insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(resp)
}

pub async fn delete_file(root: &Path, raw_name: &str) -> Result<StatusCode, StatusCode> {
    let path = resolve_existing_child(root, raw_name).await?;
    fs::remove_file(path)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rejects_traversal_and_hidden_files() {
        assert_eq!(
            sanitize_filename("../etc/passwd"),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(sanitize_filename(".."), Err(StatusCode::BAD_REQUEST));
        assert_eq!(sanitize_filename(".env"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(sanitize_filename("a/b.txt"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(sanitize_filename("a\\b.txt"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(sanitize_filename("photo.jpg").as_deref(), Ok("photo.jpg"));
    }
}
