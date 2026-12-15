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
    // starts_with('.') also rejects "." and "..".
    if trimmed.is_empty()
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
        // Never follow a symlink: its target may sit outside `root`.
        let Ok(meta) = fs::symlink_metadata(item.path()).await else {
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
/// Removes an upload's temp file when dropped, so a failed or abandoned upload (client
/// disconnect drops the handler future mid-`chunk()`) leaves no hidden file behind.
struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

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

        let mut nonce = [0u8; 4];
        let _ = getrandom::getrandom(&mut nonce);
        let tmp_name = format!(
            ".uploading-{:02x}{:02x}{:02x}{:02x}-{safe_name}",
            nonce[0], nonce[1], nonce[2], nonce[3]
        );
        let tmp_path = root.join(tmp_name);
        let mut guard = TempFileGuard(Some(tmp_path.clone()));

        let mut file = fs::File::create(&tmp_path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut written: usize = 0;

        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    written = written.saturating_add(chunk.len());
                    if written > max_bytes {
                        return Err(StatusCode::PAYLOAD_TOO_LARGE);
                    }
                    if file.write_all(&chunk).await.is_err() {
                        return Err(StatusCode::INTERNAL_SERVER_ERROR);
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(multipart_status(&e)),
            }
        }

        file.flush()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        drop(file);

        // commit_unique always consumes tmp_path once it returns.
        let committed = commit_unique(root, &tmp_path, &safe_name).await;
        guard.disarm();
        let final_path = committed?;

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

/// Move `tmp_path` to `safe_name` (or `stem-N.ext`) without ever replacing an existing file.
/// The name is claimed with `create_new` (O_EXCL, atomic and works on any filesystem) before
/// the rename, so concurrent uploads of the same name can no longer overwrite each other.
/// Always consumes `tmp_path`.
async fn commit_unique(
    root: &Path,
    tmp_path: &Path,
    safe_name: &str,
) -> Result<PathBuf, StatusCode> {
    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (safe_name, None),
    };
    for idx in 0..=999 {
        let candidate = match (idx, ext) {
            (0, _) => root.join(safe_name),
            (_, Some(e)) => root.join(format!("{stem}-{idx}.{e}")),
            (_, None) => root.join(format!("{stem}-{idx}")),
        };
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
            .await
        {
            Ok(_) => {
                if fs::rename(tmp_path, &candidate).await.is_ok() {
                    return Ok(candidate);
                }
                let _ = fs::remove_file(&candidate).await;
                let _ = fs::remove_file(tmp_path).await;
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                let _ = fs::remove_file(tmp_path).await;
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        }
    }
    let _ = fs::remove_file(tmp_path).await;
    // All 1000 names are taken: refuse rather than overwrite.
    Err(StatusCode::CONFLICT)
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
    let disp = content_disposition(filename);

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

/// RFC 6266 attachment header that is always valid ASCII: a `filename` fallback for old
/// clients plus `filename*` (RFC 5987) carrying the exact UTF-8 name. Plain
/// `filename="café.pdf"` was rejected by `HeaderValue::from_str`, so the header vanished.
fn content_disposition(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| match c {
            ' '..='~' if c != '"' && c != '\\' => c,
            _ => '_',
        })
        .collect();
    let mut encoded = String::with_capacity(name.len() * 3);
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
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
    fn content_disposition_keeps_non_ascii_names_and_is_a_valid_header() {
        let d = content_disposition("café ñ.pdf");
        assert_eq!(
            d,
            "attachment; filename=\"caf_ _.pdf\"; filename*=UTF-8''caf%C3%A9%20%C3%B1.pdf"
        );
        assert!(HeaderValue::from_str(&d).is_ok());

        let d = content_disposition(r#"a"b\c;d.txt"#);
        assert_eq!(
            d,
            "attachment; filename=\"a_b_c;d.txt\"; filename*=UTF-8''a%22b%5Cc%3Bd.txt"
        );
        assert!(HeaderValue::from_str(&d).is_ok());
    }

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
        let max_ok = "a".repeat(200);
        assert_eq!(sanitize_filename(&max_ok).as_deref(), Ok(max_ok.as_str()));
        let too_long = "a".repeat(201);
        assert_eq!(sanitize_filename(&too_long), Err(StatusCode::BAD_REQUEST));
    }

    #[tokio::test]
    async fn ensure_shared_dir_and_list_files_skip_subdirs() {
        let root = scratch_dir("list-files");
        let nested = root.join("sub");
        let ensured = ensure_shared_dir(&nested).unwrap();
        assert!(ensured.is_dir());
        assert_eq!(ensured, std::fs::canonicalize(&nested).unwrap());

        std::fs::write(ensured.join("hello.txt"), "hi").unwrap();
        std::fs::create_dir(ensured.join("subdir")).unwrap();
        let list = list_files(&ensured).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "hello.txt");
        assert_eq!(list[0].size, 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn list_files_skips_symlinks_without_following_them() {
        let root = scratch_dir("list-symlink");
        let outside = scratch_dir("list-symlink-target");
        std::fs::write(outside.join("secret.txt"), "out of tree").unwrap();
        std::fs::write(root.join("real.txt"), "in").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();

        let names: Vec<_> = list_files(&root)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["real.txt"]);

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[tokio::test]
    async fn aborted_upload_leaves_no_temp_file() {
        use axum::extract::FromRequest;
        let root = scratch_dir("upload-abort");
        // The client sends headers and part of the body, then stalls: the writer stays open.
        let (mut client, server) = tokio::io::duplex(1024);
        client
            .write_all(b"--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.txt\"\r\n\r\npartial")
            .await
            .unwrap();
        let req = axum::http::Request::builder()
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=B")
            .body(Body::from_stream(ReaderStream::new(server)))
            .unwrap();
        let multipart = Multipart::from_request(req, &()).await.unwrap();

        // Dropping the future mid-upload is what a client disconnect does to the handler.
        let upload = upload_multipart(&root, multipart, 1 << 20);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), upload)
                .await
                .is_err()
        );

        let left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "leftover files: {left:?}");
        drop(client);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("koudai-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn concurrent_commits_of_same_name_never_overwrite() {
        let root = scratch_dir("commit-race");
        let mut tmps = Vec::new();
        for i in 0..8 {
            let tmp = root.join(format!(".uploading-{i}"));
            std::fs::write(&tmp, format!("content-{i}")).unwrap();
            tmps.push(tmp);
        }
        let results = commit_all_concurrently(&root, &tmps).await;
        let mut names: Vec<_> = results.iter().map(|p| p.clone().unwrap()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 8, "two uploads got the same final path");
        let mut contents: Vec<_> = names
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        contents.sort();
        let expected: Vec<_> = (0..8).map(|i| format!("content-{i}")).collect();
        assert_eq!(contents, expected, "an upload's content was lost");
        let _ = std::fs::remove_dir_all(&root);
    }

    async fn commit_all_concurrently(
        root: &Path,
        tmps: &[PathBuf],
    ) -> Vec<Result<PathBuf, StatusCode>> {
        let handles: Vec<_> = tmps
            .iter()
            .map(|tmp| {
                let (root, tmp) = (root.to_path_buf(), tmp.clone());
                tokio::spawn(async move { commit_unique(&root, &tmp, "photo.jpg").await })
            })
            .collect();
        let mut out = Vec::new();
        for h in handles {
            out.push(h.await.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn exhausted_names_conflict_instead_of_overwriting() {
        let root = scratch_dir("commit-full");
        std::fs::write(root.join("note.txt"), "ORIGINAL").unwrap();
        for i in 1..=999 {
            std::fs::write(root.join(format!("note-{i}.txt")), "").unwrap();
        }
        let tmp = root.join(".uploading-x");
        std::fs::write(&tmp, "NEW").unwrap();
        assert_eq!(
            commit_unique(&root, &tmp, "note.txt").await,
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(
            std::fs::read_to_string(root.join("note.txt")).unwrap(),
            "ORIGINAL"
        );
        assert!(!tmp.exists(), "temp file must be cleaned up");

        // No-extension collision produces README-1 (kills !s.is_empty() guard)
        std::fs::write(root.join("README"), "v0").unwrap();
        let tmp2 = root.join(".uploading-readme");
        std::fs::write(&tmp2, "v1").unwrap();
        let committed = commit_unique(&root, &tmp2, "README").await.unwrap();
        assert_eq!(committed.file_name().unwrap(), "README-1");

        // Missing tmp file returns INTERNAL_SERVER_ERROR, not CONFLICT
        let missing = root.join(".uploading-missing");
        assert_eq!(
            commit_unique(&root, &missing, "other.txt").await,
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
