use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use flate2::{Compression, write::GzEncoder};
use ignore::WalkBuilder;
use reqwest::{blocking::Client, header};
use serde::Deserialize;
use serde_json::Value;
use tar::Builder;
use termcolor::{ColorChoice, StandardStream, WriteColor};

use crate::{constants::get_platform_management_api_url, core::hmac::AuthMode};

#[derive(Debug, Deserialize)]
pub(crate) struct UploadUrlResponse {
    #[serde(rename = "uploadUrl")]
    pub upload_url: String,
    #[serde(rename = "codeSourceUrl")]
    pub code_source_url: String,
}

/// Create a tarball of the modules directory, respecting .gitignore and .flignore.
/// Paths in the tarball are relative to `app_root`, preserving the modules_path descent
/// (e.g. if modules_path is `<app_root>/packages/modules`, files appear as `packages/modules/...`).
///
/// `build_files` are added as well when they sit outside `modules_path`: the
/// Dockerfiles (and their ignore files) the release's image build uses. A
/// scaffolded TypeScript app keeps its Dockerfile at `app_root`, so without
/// them the platform has nothing to build. Nothing else outside
/// `modules_path` is packaged.
pub(crate) fn create_app_tarball(
    app_root: &Path,
    modules_path: &Path,
    build_files: &[PathBuf],
    output_path: &Path,
) -> Result<()> {
    let tar_gz = File::create(output_path)
        .with_context(|| format!("Failed to create tarball file at {:?}", output_path))?;
    let enc = GzEncoder::new(tar_gz, Compression::default());
    let mut tar = Builder::new(enc);

    // Walk only the modules directory, respecting .gitignore and .flignore
    let walker = WalkBuilder::new(modules_path)
        .hidden(false) // Include hidden files (except those in .gitignore)
        .git_ignore(true) // Respect .gitignore
        .git_global(true) // Respect global gitignore
        .git_exclude(true) // Respect .git/info/exclude
        .require_git(false) // Works even without a .git directory
        .add_custom_ignore_filename(".flignore") // Respect .flignore for release exclusions
        .build();

    let mut file_count = 0;
    for entry in walker {
        let entry = entry.with_context(|| "Failed to read directory entry")?;
        let path = entry.path();

        if path.starts_with(app_root.join(".git")) {
            continue;
        }

        // Always exclude node_modules regardless of .gitignore
        if path.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }

        // Never ship any .env* file. Deployed containers must receive
        // configuration ONLY from injected env vars; a stray .env in the
        // release artifact (a tracked .env.template/.env.test, or a local
        // .env.local) can shadow the real environment once baked into the
        // image. .gitignore already drops .env.local, but this covers the
        // tracked placeholders and anything .gitignore misses.
        if is_env_file(path) {
            continue;
        }

        if path == output_path {
            continue;
        }

        if path.is_file() {
            // Strip app_root (not modules_path) to preserve the modules_path descent
            let relative_path = path
                .strip_prefix(app_root)
                .with_context(|| format!("Failed to get relative path for {:?}", path))?;

            tar.append_path_with_name(path, relative_path)
                .with_context(|| format!("Failed to add {:?} to tarball", relative_path))?;

            file_count += 1;
        }
    }

    for path in build_files {
        if path.starts_with(modules_path) || !path.starts_with(app_root) || !path.is_file() {
            continue;
        }
        if is_env_file(path) {
            continue;
        }
        let relative_path = path
            .strip_prefix(app_root)
            .with_context(|| format!("Failed to get relative path for {:?}", path))?;
        tar.append_path_with_name(path, relative_path)
            .with_context(|| format!("Failed to add {:?} to tarball", relative_path))?;
        file_count += 1;
    }

    tar.finish().with_context(|| "Failed to finalize tarball")?;

    if file_count == 0 {
        bail!("No files found to package. Check your .gitignore settings.");
    }

    Ok(())
}

fn is_env_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map_or(false, |n| n.starts_with(".env"))
}

fn upload_url_request_body(application_id: &str, version: &str, content_length: u64) -> Value {
    serde_json::json!({
        "applicationId": application_id,
        "version": version,
        "contentLength": content_length
    })
}

fn openapi_upload_request_body(
    application_id: &str,
    version: &str,
    content_lengths: &HashMap<String, usize>,
) -> Value {
    let mut service_names: Vec<&String> = content_lengths.keys().collect();
    service_names.sort();
    serde_json::json!({
        "applicationId": application_id,
        "version": version,
        "serviceNames": service_names,
        "contentLengths": content_lengths
    })
}

/// Ask the platform for a presigned PUT for the code archive. `content_length`
/// is the archive's size in bytes: the platform checks it against its limit
/// and signs it into the URL, so storage accepts exactly that many bytes.
/// A platform that predates sized grants ignores the field.
pub(crate) fn get_presigned_upload_url(
    application_id: &str,
    version: &str,
    content_length: u64,
    auth_mode: &AuthMode,
) -> Result<UploadUrlResponse> {
    use crate::core::http_client;

    let (url, sign_path) = if auth_mode.is_hmac() {
        (
            format!(
                "{}/releases/internal/upload-url",
                get_platform_management_api_url()
            ),
            "/internal/upload-url",
        )
    } else {
        (
            format!("{}/releases/upload-url", get_platform_management_api_url()),
            "/upload-url",
        )
    };

    let request_body = upload_url_request_body(application_id, version, content_length);

    let response =
        http_client::post_with_auth_and_sign_path(auth_mode, &url, sign_path, request_body)
            .with_context(|| "Failed to request upload URL from platform")?;

    let status = response.status();
    if !status.is_success() {
        let error_body = response
            .text()
            .unwrap_or_else(|_| "Unknown error".to_string());
        bail!(
            "Failed to get upload URL: {} (Status: {})",
            error_body,
            status
        );
    }

    response
        .json::<UploadUrlResponse>()
        .with_context(|| "Failed to parse upload URL response")
}

/// Upload tarball to S3 using presigned URL
pub(crate) fn upload_to_s3(file_path: &Path, presigned_url: &str) -> Result<()> {
    let client = Client::new();

    let file = File::open(file_path)
        .with_context(|| format!("Failed to open tarball file {:?}", file_path))?;

    let file_size = file
        .metadata()
        .with_context(|| format!("Failed to get metadata for file {:?}", file_path))?
        .len();

    let response = client
        .put(presigned_url)
        .body(file)
        .header(header::CONTENT_TYPE, "application/gzip")
        .header(header::CONTENT_LENGTH, file_size)
        .send()
        .with_context(|| "Failed to upload tarball to S3")?;

    let status = response.status();
    if !status.is_success() {
        let error_body = response
            .text()
            .unwrap_or_else(|_| "Unknown error".to_string());
        bail!(
            "Failed to upload to S3: {} (Status: {})",
            error_body,
            status
        );
    }

    let mut stdout = StandardStream::stdout(ColorChoice::Always);
    log_info!(stdout, "Uploaded {} bytes to S3", file_size);
    Ok(())
}

#[derive(Debug, Deserialize)]
pub(crate) struct OpenApiUploadUrlEntry {
    #[serde(rename = "uploadUrl")]
    pub upload_url: String,
    #[serde(rename = "s3Key")]
    pub s3_key: String,
}

/// Get batch presigned URLs for uploading OpenAPI specs to S3.
/// `content_lengths` is each service's document size in bytes, signed into its URL.
pub(crate) fn get_openapi_upload_urls(
    application_id: &str,
    version: &str,
    content_lengths: &HashMap<String, usize>,
    auth_mode: &AuthMode,
) -> Result<HashMap<String, OpenApiUploadUrlEntry>> {
    use crate::core::http_client;

    let (url, sign_path) = if auth_mode.is_hmac() {
        (
            format!(
                "{}/releases/internal/openapi-upload-urls",
                get_platform_management_api_url()
            ),
            "/internal/openapi-upload-urls",
        )
    } else {
        (
            format!(
                "{}/releases/openapi-upload-urls",
                get_platform_management_api_url()
            ),
            "/openapi-upload-urls",
        )
    };

    let request_body = openapi_upload_request_body(application_id, version, content_lengths);

    let response =
        http_client::post_with_auth_and_sign_path(auth_mode, &url, sign_path, request_body)
            .with_context(|| "Failed to request OpenAPI upload URLs from platform")?;

    let status = response.status();
    if !status.is_success() {
        let error_body = response
            .text()
            .unwrap_or_else(|_| "Unknown error".to_string());
        bail!(
            "Failed to get OpenAPI upload URLs: {} (Status: {})",
            error_body,
            status
        );
    }

    let wrapper: serde_json::Value = response
        .json()
        .with_context(|| "Failed to parse OpenAPI upload URL response")?;

    // Response is { urls: { serviceName: { uploadUrl, s3Key } } }
    let urls_value = wrapper
        .get("urls")
        .ok_or_else(|| anyhow::anyhow!("Missing 'urls' field in response"))?;

    serde_json::from_value(urls_value.clone())
        .with_context(|| "Failed to parse OpenAPI upload URLs from response")
}

/// Serialize a JSON value for upload. The size of these exact bytes is what
/// the upload URL is signed for.
pub(crate) fn json_upload_bytes(json_value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(json_value).with_context(|| "Failed to serialize JSON for S3 upload")
}

/// Upload serialized JSON to S3 using a presigned URL
pub(crate) fn upload_json_to_s3(json_bytes: Vec<u8>, presigned_url: &str) -> Result<()> {
    let client = Client::new();

    let response = client
        .put(presigned_url)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, json_bytes.len())
        .body(json_bytes)
        .send()
        .with_context(|| "Failed to upload JSON to S3")?;

    let status = response.status();
    if !status.is_success() {
        let error_body = response
            .text()
            .unwrap_or_else(|_| "Unknown error".to_string());
        bail!(
            "Failed to upload JSON to S3: {} (Status: {})",
            error_body,
            status
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};

    use flate2::read::GzDecoder;
    use tar::Archive;
    use tempfile::TempDir;

    use super::{
        create_app_tarball, json_upload_bytes, openapi_upload_request_body, upload_url_request_body,
    };

    #[test]
    fn upload_url_request_states_the_archive_size() {
        let body = upload_url_request_body("app", "1.2.3", 4096);
        assert_eq!(body["applicationId"], "app");
        assert_eq!(body["version"], "1.2.3");
        assert_eq!(body["contentLength"], 4096);
    }

    #[test]
    fn openapi_upload_request_states_each_document_size() {
        let spec = serde_json::json!({ "v1": { "openapi": "3.1.0" } });
        let bytes = json_upload_bytes(&spec).unwrap();
        let lengths = std::collections::HashMap::from([
            ("worker".to_string(), 7usize),
            ("api".to_string(), bytes.len()),
        ]);
        let body = openapi_upload_request_body("app", "1.2.3", &lengths);
        assert_eq!(body["serviceNames"], serde_json::json!(["api", "worker"]));
        assert_eq!(body["contentLengths"]["api"], bytes.len());
        assert_eq!(body["contentLengths"]["worker"], 7);
    }

    #[test]
    fn create_app_tarball_includes_generated_rust_and_typescript_sdks() {
        let temp_dir = TempDir::new().unwrap();
        let app_root = temp_dir.path();
        fs::create_dir_all(app_root.join(".forklaunch")).unwrap();
        fs::create_dir_all(app_root.join("crates").join("accounts").join("src")).unwrap();
        fs::create_dir_all(
            app_root
                .join("sdks")
                .join("rust")
                .join("accounts-sdk")
                .join("src"),
        )
        .unwrap();
        fs::create_dir_all(app_root.join("sdks").join("typescript").join("src")).unwrap();
        fs::create_dir_all(app_root.join("target").join("debug")).unwrap();
        fs::create_dir_all(app_root.join("node_modules").join("ignored")).unwrap();

        fs::write(app_root.join(".gitignore"), "target\n").unwrap();
        fs::write(app_root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(
            app_root
                .join("crates")
                .join("accounts")
                .join("src")
                .join("lib.rs"),
            "pub fn accounts() {}\n",
        )
        .unwrap();
        fs::write(
            app_root
                .join("sdks")
                .join("rust")
                .join("accounts-sdk")
                .join("src")
                .join("lib.rs"),
            "pub struct AccountsClient;\n",
        )
        .unwrap();
        fs::write(
            app_root
                .join("sdks")
                .join("typescript")
                .join("src")
                .join("index.ts"),
            "export const sdk = {};\n",
        )
        .unwrap();
        fs::write(
            app_root.join("target").join("debug").join("ignored"),
            "ignored",
        )
        .unwrap();
        fs::write(
            app_root
                .join("node_modules")
                .join("ignored")
                .join("package.json"),
            "{}",
        )
        .unwrap();

        let tarball_path = app_root.join(".forklaunch").join("release-code.tar.gz");
        create_app_tarball(app_root, app_root, &[], &tarball_path).unwrap();

        let tarball = File::open(tarball_path).unwrap();
        let decoder = GzDecoder::new(tarball);
        let mut archive = Archive::new(decoder);
        let mut entries = archive
            .entries()
            .unwrap()
            .map(|entry| entry.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect::<Vec<_>>();
        entries.sort();

        assert!(entries.contains(&"Cargo.toml".to_string()));
        assert!(entries.contains(&"crates/accounts/src/lib.rs".to_string()));
        assert!(entries.contains(&"sdks/rust/accounts-sdk/src/lib.rs".to_string()));
        assert!(entries.contains(&"sdks/typescript/src/index.ts".to_string()));
        assert!(!entries.iter().any(|entry| entry.starts_with("target/")));
        assert!(
            !entries
                .iter()
                .any(|entry| entry.starts_with("node_modules/"))
        );
    }

    #[test]
    fn create_app_tarball_adds_only_the_build_files_outside_modules() {
        let temp_dir = TempDir::new().unwrap();
        let app_root = temp_dir.path();
        let modules = app_root.join("src/modules");
        for file in [
            "Dockerfile",
            "Dockerfile.dockerignore",
            "notes.txt",
            ".env",
            "src/modules/package.json",
            "src/modules/orders/index.ts",
            "src/modules/.env.local",
        ] {
            let path = app_root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x\n").unwrap();
        }

        let tarball_path = app_root.join(".forklaunch").join("release-code.tar.gz");
        fs::create_dir_all(tarball_path.parent().unwrap()).unwrap();
        create_app_tarball(
            app_root,
            &modules,
            &[
                app_root.join("Dockerfile"),
                app_root.join("Dockerfile.dockerignore"),
                // Never packaged, even when named: an env file, a file that
                // is already in modules, and one that does not exist.
                app_root.join(".env"),
                modules.join("package.json"),
                app_root.join("Missing.Dockerfile"),
            ],
            &tarball_path,
        )
        .unwrap();

        let tarball = File::open(tarball_path).unwrap();
        let mut archive = Archive::new(GzDecoder::new(tarball));
        let mut entries = archive
            .entries()
            .unwrap()
            .map(|entry| entry.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect::<Vec<_>>();
        entries.sort();

        assert_eq!(
            entries,
            vec![
                "Dockerfile",
                "Dockerfile.dockerignore",
                "src/modules/orders/index.ts",
                "src/modules/package.json",
            ]
        );
    }
}
