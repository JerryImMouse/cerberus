use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use chrono::Utc;
use futures_util::StreamExt;
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt},
};
use url::Url;

use super::UpdateProvider;
use crate::{
    config::ManifestAuth,
    updates::{UResult, UpdateError, utils::extract_build},
    utils,
};

#[derive(Debug)]
pub struct ManifestUpdateProvider {
    manifest_url: Url,
    auth: Option<ManifestAuth>,
    client: Client,
}

impl ManifestUpdateProvider {
    pub fn new(manifest_url: Url, auth: Option<ManifestAuth>) -> Self {
        let client = Client::builder()
            .user_agent("cerberus")
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .build()
            .expect("shouldn't happen");
        Self {
            manifest_url,
            auth,
            client,
        }
    }

    fn get(&self, url: &Url) -> reqwest::RequestBuilder {
        let mut req = self.client.get(url.clone());
        if let Some(auth) = &self.auth {
            if self.trusted(auth, url) {
                req = req.basic_auth(&auth.username, Some(&auth.password));
            } else {
                tracing::info!(
                    %url,
                    "not on the manifest's host; sending it without update.authentication \
                     (list the host in update.authentication.hosts if it needs them)"
                );
            }
        }
        req
    }

    // the manifest decides where builds come from, so it must not be able to
    // send the credentials anywhere it likes
    fn trusted(&self, auth: &ManifestAuth, url: &Url) -> bool {
        url.origin() == self.manifest_url.origin()
            || url
                .host_str()
                .is_some_and(|host| auth.hosts.iter().any(|h| h.eq_ignore_ascii_case(host)))
    }

    pub async fn fetch_manifest(&self) -> UResult<ManifestInfo> {
        tracing::debug!(manifest_url = %self.manifest_url, "fetching build manifest");
        let res = self
            .get(&self.manifest_url)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        res.error_for_status_ref()?;
        let manifest = res.json().await?;
        Ok(manifest)
    }

    #[tracing::instrument(skip_all, fields(version = %version, rid = tracing::field::Empty))]
    async fn download_and_install<'a, P: AsRef<Path> + Send>(
        &self,
        version: &'a str,
        info: &VersionInfo,
        path: P,
    ) -> UResult<&'a str> {
        let keys: Vec<String> = info.server.keys().cloned().collect();
        let rid = utils::rid::find_rid(&keys, None).ok_or(UpdateError::NoRid)?;
        tracing::Span::current().record("rid", rid.as_str());
        let build = &info.server[&rid];

        let res = self.get(&build.url).send().await?;
        res.error_for_status_ref()?;
        let total = res.content_length();
        tracing::info!(url = %build.url, total, "downloading server binary");

        let mut file = File::from_std(tempfile::tempfile()?);
        let mut hasher = Sha256::new();
        let mut stream = res.bytes_stream();

        let start = Instant::now();
        let mut last_log = start;
        let mut downloaded = 0u64;

        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            downloaded += chunk.len() as u64;
            hasher.update(&chunk);
            file.write_all(&chunk).await?;

            if last_log.elapsed() >= Duration::from_secs(5) {
                tracing::debug!(downloaded, total, "download progress");
                last_log = Instant::now();
            }
        }
        file.flush().await?;

        let secs = start.elapsed().as_secs_f64();
        let mib_per_s = (downloaded as f64 / 1_048_576.0 / secs.max(0.001) * 10.0).round() / 10.0;
        tracing::info!(
            bytes = downloaded,
            elapsed_s = secs,
            mib_per_s,
            "download finished"
        );

        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(&build.sha256) {
            tracing::error!(expected = %build.sha256, %actual, "hash mismatch");
            return Err(UpdateError::HashMismatch {
                expected: build.sha256.clone(),
                got: actual,
            });
        }
        tracing::debug!(sha256 = %actual, "hash verified");

        file.seek(std::io::SeekFrom::Start(0)).await?;
        let file = file.into_std().await;
        let dest = path.as_ref().to_owned();

        tracing::info!(dest = %dest.display(), "extracting zip");
        let t = Instant::now();
        let dest_log = dest.clone();
        tokio::task::spawn_blocking(move || -> UResult<()> {
            // extract next to the target and swap at the end, so a failed
            // extraction never destroys the currently installed version.
            let staging = sibling(&dest, ".new");
            if staging.exists() {
                std::fs::remove_dir_all(&staging)?;
            }
            std::fs::create_dir_all(&staging)?;

            if let Err(e) = extract_build(staging.clone(), file) {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e);
            }

            if dest.exists() {
                std::fs::remove_dir_all(&dest)?;
            }
            std::fs::rename(&staging, &dest)?;
            Ok(())
        })
        .await??;

        tracing::info!(
            dest = %dest_log.display(),
            elapsed_ms = t.elapsed().as_millis() as u64,
            "extracted"
        );

        Ok(version)
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

fn latest_version(manifest: &ManifestInfo) -> Option<&str> {
    manifest
        .builds
        .iter()
        .max_by_key(|(_, build)| build.time)
        .map(|(key, _)| key.as_str())
}

#[async_trait::async_trait]
impl UpdateProvider for ManifestUpdateProvider {
    async fn check_for_updates(&self, current_version: Option<String>) -> UResult<bool> {
        let manifest = self.fetch_manifest().await?;
        Ok(match latest_version(&manifest) {
            Some(latest) => current_version.as_deref() != Some(latest),
            None => false,
        })
    }

    async fn run_update(
        &self,
        current_version: Option<String>,
        path: PathBuf,
    ) -> UResult<Option<String>> {
        let manifest = self.fetch_manifest().await?;

        let Some(latest) = latest_version(&manifest) else {
            tracing::info!("no versions found, no updates");
            return Ok(None);
        };

        if current_version.as_deref() == Some(latest) {
            tracing::info!(%latest, "already up to date");
            return Ok(None);
        }

        tracing::info!(%latest, current_version = ?current_version, "updating");

        let info = &manifest.builds[latest];
        let v = self.download_and_install(latest, info, path).await?;
        tracing::info!(version = %v, previous = ?current_version, "update installed");
        Ok(Some(v.to_string()))
    }
}

#[derive(Debug, Deserialize)]
pub struct ManifestInfo {
    builds: HashMap<String, VersionInfo>,
}

#[derive(Debug, Deserialize)]
pub struct VersionInfo {
    time: chrono::DateTime<Utc>,
    server: HashMap<String, DownloadInfo>,
}

#[derive(Debug, Deserialize)]
pub struct DownloadInfo {
    url: Url,
    sha256: String,
}

#[cfg(test)]
mod test {
    use std::sync::{Arc, Mutex};

    use axum::{Router, http::HeaderMap, routing::get};

    use super::*;

    type Seen = Arc<Mutex<Vec<Option<String>>>>;

    async fn serve(app: Router) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    }

    // a CDN on 127.0.0.1 whose manifest points the build at `build_host` on
    // the same port; returns the manifest url and what each build request
    // carried as Authorization
    async fn cdn(build_host: &'static str) -> (Url, Seen) {
        let seen: Seen = Default::default();
        let record = seen.clone();
        let port: Arc<Mutex<u16>> = Default::default();
        let own_port = port.clone();
        let rid = crate::utils::rid::runtime_identifier().unwrap();
        let app = Router::new()
            .route(
                "/build.zip",
                get(move |headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .map(|v| v.to_str().unwrap().to_string());
                    record.lock().unwrap().push(auth);
                    "not a zip"
                }),
            )
            .route(
                "/manifest",
                get(move || async move {
                    let url = format!(
                        "http://{build_host}:{}/build.zip",
                        own_port.lock().unwrap()
                    );
                    format!(
                        r#"{{"builds":{{"v1":{{"time":"2026-01-01T00:00:00Z","server":{{"{rid}":{{"url":"{url}","sha256":"00"}}}}}}}}}}"#
                    )
                }),
            );
        let bound = serve(app).await;
        *port.lock().unwrap() = bound;
        let url = format!("http://127.0.0.1:{bound}/manifest")
            .parse()
            .unwrap();
        (url, seen)
    }

    fn auth() -> ManifestAuth {
        toml::from_str("username = \"cdn-user\"\npassword = \"cdn-secret\"").unwrap()
    }

    fn auth_for(hosts: &[&str]) -> ManifestAuth {
        ManifestAuth {
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            ..auth()
        }
    }

    async fn download(manifest: Url, auth: ManifestAuth) {
        let dir = tempfile::tempdir().unwrap();
        // the stub build is not a zip, so the install itself always fails
        let _ = ManifestUpdateProvider::new(manifest, Some(auth))
            .run_update(None, dir.path().join("bin"))
            .await;
    }

    #[tokio::test]
    async fn credentials_go_to_the_manifest_host() {
        let (manifest, seen) = cdn("127.0.0.1").await;
        download(manifest, auth()).await;
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].as_deref().is_some_and(|a| a.starts_with("Basic ")));
    }

    #[tokio::test]
    async fn credentials_stay_off_other_hosts() {
        let (manifest, seen) = cdn("localhost").await;
        download(manifest, auth()).await;
        assert_eq!(*seen.lock().unwrap(), [None]);
    }

    #[tokio::test]
    async fn credentials_go_to_listed_hosts() {
        let (manifest, seen) = cdn("localhost").await;
        download(manifest, auth_for(&["LocalHost"])).await;
        let seen = seen.lock().unwrap().clone();
        assert!(seen[0].as_deref().is_some_and(|a| a.starts_with("Basic ")));
    }
}
