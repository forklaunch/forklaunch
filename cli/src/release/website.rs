//! Prepare a website release from a committed application snapshot.
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{constants::get_platform_management_api_url, core::http_client};

const EXPANDED: u64 = 256 * 1024 * 1024;
const COMPRESSED: usize = 64 * 1024 * 1024;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git").current_dir(root).args(args).output()?;
    ensure!(
        result.status.success(),
        "git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim_end().to_owned())
}

pub(super) struct Snapshot {
    _temp: tempfile::TempDir,
    pub root: PathBuf,
    pub source_root: PathBuf,
    pub commit: String,
    pub branch: String,
    source_hash: String,
}

impl Snapshot {
    pub fn new(root: &Path) -> Result<Self> {
        ensure!(
            git(
                root,
                &[
                    "status",
                    "--porcelain",
                    "--",
                    ".",
                    ":(exclude).forklaunch/release-manifest.json",
                    ":(exclude).forklaunch/release-website.tar.gz"
                ]
            )?
            .is_empty(),
            "Commit application changes before creating a website release"
        );
        let commit = git(root, &["rev-parse", "HEAD"])?;
        let branch = git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let prefix = git(root, &["rev-parse", "--show-prefix"])?;
        let tree = format!("{commit}:{}", prefix.trim_end_matches('/'));
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("snapshot.tar");
        let output = fs::File::create(&path)?;
        let status = Command::new("git")
            .current_dir(root)
            .args([
                "archive",
                "--format=tar",
                "--mtime=2000-01-01T00:00:00Z",
                &tree,
            ])
            .stdout(output)
            .status()?;
        ensure!(status.success(), "Cannot archive the committed application");
        ensure!(
            fs::metadata(&path)?.len() <= EXPANDED,
            "Application source exceeds 256 MiB"
        );
        let source = fs::read(path)?;
        let source_hash = hash(&source);
        let source_root = temp.path().join("source");
        let root = temp.path().join("build");
        for path in [&source_root, &root] {
            fs::create_dir(path)?;
            unpack_source(&source, path)?;
        }
        Ok(Self {
            root: root.canonicalize()?,
            source_root: source_root.canonicalize()?,
            _temp: temp,
            commit,
            branch,
            source_hash,
        })
    }
}

fn unpack_source(source: &[u8], root: &Path) -> Result<()> {
    let mut links = Vec::new();
    for entry in tar::Archive::new(source).entries()? {
        let mut entry = entry?;
        let name = entry.path()?.into_owned();
        ensure!(
            name.components().all(|p| matches!(p, Component::Normal(_))),
            "Invalid snapshot path"
        );
        let dest = root.join(&name);
        if entry.header().entry_type().is_symlink() {
            links.push((
                dest,
                entry
                    .link_name()?
                    .context("Missing link target")?
                    .into_owned(),
            ));
        } else {
            ensure!(
                entry.header().entry_type().is_file() || entry.header().entry_type().is_dir(),
                "Unsupported snapshot entry: {}",
                name.display()
            );
            entry.unpack_in(&root)?;
        }
    }
    // Materialize only regular source files. Deferred resolution means no
    // archive entry can write through a link during extraction.
    for (dest, target) in links {
        let source = dest
            .parent()
            .context("Invalid link path")?
            .join(target)
            .canonicalize()?;
        ensure!(
            source.starts_with(root.canonicalize()?) && source.is_file(),
            "Link outside application source: {}",
            dest.display()
        );
        ensure!(
            !dest.starts_with(root.join("website"))
                && !source
                    .strip_prefix(root.canonicalize()?)?
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with(".env")),
            "Invalid symbolic link in source"
        );
        fs::copy(source, dest)?;
    }
    Ok(())
}

fn hash(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn archive(
    root: &Path,
    modules: &Path,
    build_files: &[PathBuf],
    built_root: &Path,
) -> Result<Vec<u8>> {
    let site = built_root.join("website");
    ensure!(
        fs::symlink_metadata(&site).is_ok_and(|m| m.is_dir()),
        "The build must produce a website/ directory"
    );
    let mut paths = BTreeMap::new();
    for walk_root in [root, site.as_path()] {
        for item in ignore::WalkBuilder::new(walk_root)
            .hidden(false)
            .require_git(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false)
            .add_custom_ignore_filename(".flignore")
            .build()
        {
            let entry = item?;
            let path = entry.path();
            if walk_root == root && path.starts_with(root.join("website")) {
                continue;
            }
            if walk_root == site && entry.file_type().is_some_and(|ty| ty.is_symlink()) {
                bail!("Website contains a symbolic link");
            }
            let name = path.strip_prefix(if walk_root == root { root } else { built_root })?;
            ensure!(
                !name.starts_with("src/modules/iam/public-website"),
                "Found a second website root"
            );
            if !entry.file_type().is_some_and(|ty| ty.is_file())
                || !(path.starts_with(modules)
                    || path.starts_with(&site)
                    || build_files.iter().any(|p| p == path))
            {
                continue;
            }
            if name.components().any(|p| {
                p.as_os_str() == ".git"
                    || p.as_os_str() == "node_modules"
                    || p.as_os_str().to_string_lossy().starts_with(".env")
            }) {
                continue;
            }
            let key = name
                .to_str()
                .context("Archive paths must be UTF-8")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            ensure!(
                !key.chars().any(|c| c.is_control() || c == ':' || c == '\\'),
                "Invalid archive path: {key}"
            );
            if let Some(asset) = key.strip_prefix("website/") {
                if asset == ".forklaunch-website.json" {
                    ensure!(
                        fs::metadata(path)?.len() <= 4096
                            && serde_json::from_slice::<Value>(&fs::read(path)?)?["version"] == 1,
                        "Invalid website marker"
                    );
                } else {
                    let ext = asset.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
                    ensure!(!asset.split('/').any(|p| p.starts_with('.')) && "html js css json svg png jpg jpeg webp ico woff woff2 wasm glb gltf avif gif mp4 webm hdr ktx2 txt".split_whitespace().any(|allowed| ext == allowed), "Unsupported website asset: {asset}");
                }
            }
            paths.insert(key, path.to_path_buf());
        }
    }
    ensure!(
        paths.contains_key("website/index.html")
            && paths.contains_key("website/.forklaunch-website.json"),
        "The website needs index.html and a version-1 .forklaunch-website.json marker"
    );
    ensure!(paths.len() <= 20000, "Release exceeds 20,000 entries");
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    let mut size = 1024u64;
    for (name, path) in paths {
        let file = fs::File::open(path)?;
        let meta = file.metadata()?;
        size += 512 + meta.len().div_ceil(512) * 512;
        ensure!(size <= EXPANDED, "Expanded release exceeds 256 MiB");
        let mut header = tar::Header::new_ustar();
        header.set_metadata_in_mode(&meta, tar::HeaderMode::Deterministic);
        header.set_path(&name)?;
        header.set_cksum();
        builder.append(&header, file)?;
    }
    let bytes = builder.into_inner()?.finish()?;
    ensure!(
        bytes.len() <= COMPRESSED,
        "Compressed release exceeds 64 MiB"
    );
    Ok(bytes)
}

fn post(path: &str, body: Value) -> Result<Value> {
    let res = http_client::post(
        &format!("{}{path}", get_platform_management_api_url()),
        body,
    )?;
    if !res.status().is_success() {
        bail!(
            "{} returned {}: {}",
            path,
            res.status(),
            res.text().unwrap_or_default()
        );
    }
    Ok(res.json()?)
}

pub(super) fn publish(snapshot: &Snapshot, bytes: Vec<u8>, mut body: Value) -> Result<()> {
    let manifest = &body["manifest"];
    let app = body["applicationId"]
        .as_str()
        .context("Missing application id")?;
    let version = manifest["version"]
        .as_str()
        .context("Missing release version")?;
    let exe = fs::read(std::env::current_exe()?)?;
    let digest = hash(&bytes);
    let registration = post(
        "/releases/prepared-builds",
        json!({
            "applicationId": app, "version":version, "jobId":uuid::Uuid::new_v4(),
            "sourceCommit":snapshot.commit, "branch":snapshot.branch, "sourceSha256":snapshot.source_hash,
            "cliSha256":hash(&exe), "manifest":manifest
        }),
    )?;
    let mut normalized = registration["manifest"].clone();
    for field in ["applicationId", "version", "gitCommit", "gitBranch"] {
        ensure!(
            normalized[field] == manifest[field],
            "Prepared release identity changed"
        );
    }
    // Match the platform’s ECMAScript number encoding and UTF-16 key order.
    let manifest_hash = hash(&serde_json_canonicalizer::to_vec(&normalized)?);
    ensure!(
        normalized.get("codeSourceUrl").is_none()
            && registration["manifestSha256"] == manifest_hash,
        "Platform returned an invalid prepared manifest"
    );
    let intent = registration["intentId"]
        .as_str()
        .context("Missing prepared intent")?;
    uuid::Uuid::parse_str(intent)?;
    let artifact = json!({"intentId":intent,"artifactSha256":digest,"artifactBytes":bytes.len(),"manifestSha256":manifest_hash});
    let destination = post(
        "/releases/upload-url",
        json!({"applicationId":app,"version":version,"preparedArtifact":artifact}),
    )?;
    let key = format!("/releases/{app}/{version}/prepared/{digest}/code.tar.gz");
    let (upload, source) = upload_destination(&destination, &key)?;
    let checksum = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&bytes));
    let response = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .put(upload)
        .timeout(Duration::from_secs(300))
        .header("Content-Type", "application/gzip")
        .header("If-None-Match", "*")
        .header("x-amz-checksum-sha256", checksum)
        .body(bytes)
        .send()
        .map_err(|e| e.without_url())?;
    ensure!(
        response.status().is_success()
            || response.status() == reqwest::StatusCode::PRECONDITION_FAILED,
        "Prepared upload failed ({})",
        response.status()
    );
    normalized["codeSourceUrl"] = Value::String(source);
    body["manifest"] = normalized;
    body["preparedArtifact"] = artifact;
    post("/releases", body)?;
    Ok(())
}

fn upload_destination(destination: &Value, key: &str) -> Result<(url::Url, String)> {
    let source = url::Url::parse(
        destination["codeSourceUrl"]
            .as_str()
            .context("Missing release storage destination.")?,
    )
    .context("Invalid storage destination")?;
    let upload = url::Url::parse(
        destination["uploadUrl"]
            .as_str()
            .context("Missing release upload URL.")?,
    )
    .map_err(|_| anyhow::anyhow!("Invalid upload URL"))?;
    let bucket = source
        .host_str()
        .context("Invalid release storage bucket.")?;
    let host = upload.host_str().unwrap_or("");
    let region_valid = |region: &str| {
        let parts: Vec<_> = region.split('-').collect();
        parts.len() >= 3
            && parts[0].len() == 2
            && parts[..parts.len() - 1]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase()))
            && parts
                .last()
                .is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    let s3_host = |host: &str| {
        host == "s3.amazonaws.com"
            || host
                .strip_prefix("s3.")
                .and_then(|h| h.strip_suffix(".amazonaws.com"))
                .is_some_and(region_valid)
    };
    let bucket_valid = (3..=63).contains(&bucket.len())
        && bucket
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && bucket
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && bucket
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !bucket.contains("..")
        && !bucket.contains(".-")
        && !bucket.contains("-.")
        && bucket.parse::<std::net::Ipv4Addr>().is_err();
    let virtual_host = host
        .strip_prefix(&format!("{bucket}."))
        .is_some_and(s3_host);
    let path_style = s3_host(host);
    let expected_upload_path = if path_style {
        format!("/{bucket}{key}")
    } else {
        key.to_owned()
    };
    // URL parsers normalize dot segments and backslashes. Reject those spellings,
    // rather than accepting a different raw destination that normalizes into scope.
    let raw_path_matches = |field: &str, parsed: &url::Url| {
        destination[field]
            .as_str()
            .and_then(|raw| raw.split_once("://"))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(_, path)| format!("/{}", path.split(['?', '#']).next().unwrap_or("")))
            .is_some_and(|raw| raw == parsed.path() && !raw.contains('\\'))
    };
    if source.scheme() != "s3"
        || !bucket_valid
        || source.port().is_some()
        || !raw_path_matches("codeSourceUrl", &source)
        || source.path() != key
        || source.query().is_some()
        || source.fragment().is_some()
        || !source.username().is_empty()
        || source.password().is_some()
        || upload.scheme() != "https"
        || !(virtual_host || path_style)
        || !raw_path_matches("uploadUrl", &upload)
        || upload.path() != expected_upload_path
        || upload.port().is_some()
        || upload.fragment().is_some()
        || !upload.username().is_empty()
        || upload.password().is_some()
    {
        bail!("ForkLaunch returned an unexpected release upload destination");
    }
    Ok((upload, source.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_includes_built_site_and_excludes_local_configuration() {
        let src = tempfile::tempdir().unwrap();
        let build = tempfile::tempdir().unwrap();
        let modules = src.path().join("modules");
        fs::create_dir(&modules).unwrap();
        fs::write(modules.join("service.rs"), "source").unwrap();
        fs::write(modules.join(".env.local"), "excluded").unwrap();
        fs::write(src.path().join("outside"), "excluded").unwrap();
        let site = build.path().join("website");
        fs::create_dir(&site).unwrap();
        fs::write(site.join(".forklaunch-website.json"), r#"{"version":1}"#).unwrap();
        fs::write(site.join("index.html"), "built").unwrap();
        let prepare = || archive(src.path(), &modules, &[], build.path());
        let bytes = prepare().unwrap();
        assert_eq!(bytes, prepare().unwrap());
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
        let names: Vec<_> = tar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "modules/service.rs",
                "website/.forklaunch-website.json",
                "website/index.html"
            ]
            .map(PathBuf::from)
        );
        fs::write(site.join("private.pem"), "invalid").unwrap();
        assert!(prepare().is_err());
    }

    #[test]
    fn upload_must_match_the_reserved_bucket_and_exact_object() {
        let key = "/releases/app/1.0.0/prepared/hash/code.tar.gz";
        let grant = |host: &str| json!({"codeSourceUrl":format!("s3://test-release{key}"),"uploadUrl":format!("https://{host}{key}?signed")});
        assert!(upload_destination(&grant("test-release.s3.us-east-1.amazonaws.com"), key).is_ok());
        assert!(upload_destination(&grant("different.s3.us-east-1.amazonaws.com"), key).is_err());
    }
}
