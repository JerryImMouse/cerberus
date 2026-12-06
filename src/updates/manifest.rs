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
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{UpdatePolicy, UpdateProvider};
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
        cancel: &CancellationToken,
    ) -> UResult<&'a str> {
        let keys: Vec<String> = info.server.keys().cloned().collect();
        let rid = utils::rid::find_rid(&keys, None).ok_or(UpdateError::NoRid)?;
        tracing::Span::current().record("rid", rid.as_str());
        let build = &info.server[&rid];

        let res = cancellable(cancel, async { Ok(self.get(&build.url).send().await?) }).await?;
        res.error_for_status_ref()?;
        let total = res.content_length();
        tracing::info!(url = %build.url, total, "downloading server binary");

        let mut file = File::from_std(tempfile::tempfile()?);
        let mut hasher = Sha256::new();
        let mut stream = res.bytes_stream();

        let start = Instant::now();
        let mut last_log = start;
        let mut downloaded = 0u64;

        while let Some(chunk) = cancellable(cancel, async { Ok(stream.next().await) }).await? {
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
            swap_in(&staging, &dest)?;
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

async fn cancellable<T>(
    cancel: &CancellationToken,
    step: impl Future<Output = UResult<T>>,
) -> UResult<T> {
    tokio::select! {
        res = step => res,
        _ = cancel.cancelled() => Err(UpdateError::Cancelled),
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

// moves `staging` to `dest`, keeping what was at `dest` as `dest.prev`
fn swap_in(staging: &Path, dest: &Path) -> std::io::Result<()> {
    if dest.exists() {
        let prev = sibling(dest, ".prev");
        if prev.exists() {
            std::fs::remove_dir_all(&prev)?;
        }
        std::fs::rename(dest, &prev)?;
    }
    std::fs::rename(staging, dest)
}

fn latest_version(manifest: &ManifestInfo) -> Option<&str> {
    manifest
        .builds
        .iter()
        .max_by_key(|(_, build)| build.time)
        .map(|(key, _)| key.as_str())
}

// only the newest build is ever a target, so skipping it means waiting for a
// newer one rather than falling back to an older one
fn target<'m>(manifest: &'m ManifestInfo, policy: &UpdatePolicy) -> UResult<Option<&'m str>> {
    if let Some(pin) = &policy.pin {
        return match manifest.builds.get_key_value(pin) {
            Some((version, _)) => Ok(Some(version.as_str())),
            None => Err(UpdateError::PinNotFound(pin.clone())),
        };
    }
    Ok(latest_version(manifest).filter(|latest| policy.skip.as_deref() != Some(*latest)))
}

#[async_trait::async_trait]
impl UpdateProvider for ManifestUpdateProvider {
    async fn check_for_updates(
        &self,
        current_version: Option<String>,
        policy: &UpdatePolicy,
    ) -> UResult<bool> {
        let manifest = self.fetch_manifest().await?;
        Ok(target(&manifest, policy)?.is_some_and(|t| current_version.as_deref() != Some(t)))
    }

    async fn run_update(
        &self,
        current_version: Option<String>,
        policy: &UpdatePolicy,
        path: PathBuf,
        cancel: &CancellationToken,
    ) -> UResult<Option<String>> {
        let manifest = cancellable(cancel, self.fetch_manifest()).await?;

        let Some(wanted) = target(&manifest, policy)? else {
            tracing::info!(?policy, "no build to install");
            return Ok(None);
        };

        if current_version.as_deref() == Some(wanted) {
            tracing::info!(%wanted, "already up to date");
            return Ok(None);
        }

        tracing::info!(%wanted, current_version = ?current_version, "updating");

        let info = &manifest.builds[wanted];
        let v = self
            .download_and_install(wanted, info, path, cancel)
            .await?;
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
            .run_update(
                None,
                &UpdatePolicy::default(),
                dir.path().join("bin"),
                &CancellationToken::new(),
            )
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

    fn manifest() -> ManifestInfo {
        serde_json::from_str(
            r#"{"builds":{
                "old":{"time":"2026-01-01T00:00:00Z","server":{}},
                "new":{"time":"2026-02-01T00:00:00Z","server":{}}
            }}"#,
        )
        .unwrap()
    }

    fn policy(pin: Option<&str>, skip: Option<&str>) -> UpdatePolicy {
        UpdatePolicy {
            pin: pin.map(str::to_string),
            skip: skip.map(str::to_string),
        }
    }

    #[test]
    fn target_is_the_newest_build_unless_skipped_or_pinned() {
        let m = manifest();
        assert_eq!(target(&m, &policy(None, None)).unwrap(), Some("new"));
        // a skipped newest build means no update, never a step back
        assert_eq!(target(&m, &policy(None, Some("new"))).unwrap(), None);
        assert_eq!(target(&m, &policy(None, Some("old"))).unwrap(), Some("new"));
        assert_eq!(
            target(&m, &policy(Some("old"), Some("old"))).unwrap(),
            Some("old")
        );
        assert!(matches!(
            target(&m, &policy(Some("gone"), None)),
            Err(UpdateError::PinNotFound(_))
        ));
    }

    #[test]
    fn swap_keeps_the_replaced_build() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, new) = (dir.path().join("bin"), dir.path().join("bin.new"));
        let install = |version: &str| {
            std::fs::create_dir_all(&new).unwrap();
            std::fs::write(new.join("version"), version).unwrap();
            swap_in(&new, &bin).unwrap();
        };
        let read =
            |name: &str| std::fs::read_to_string(dir.path().join(name).join("version")).unwrap();

        install("v1");
        assert_eq!(read("bin"), "v1");
        assert!(!dir.path().join("bin.prev").exists());
        install("v2");
        install("v3");
        assert_eq!((read("bin"), read("bin.prev")), ("v3".into(), "v2".into()));
        assert!(!new.exists());
    }

    #[tokio::test]
    async fn cancel_ends_a_stuck_download_without_touching_the_install() {
        let rid = crate::utils::rid::runtime_identifier().unwrap();
        let port: Arc<Mutex<u16>> = Default::default();
        let own_port = port.clone();
        let app = Router::new()
            .route(
                "/build.zip",
                // a CDN that sends a little and then nothing, forever
                get(|| async {
                    let first = futures_util::stream::once(async {
                        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"PK"))
                    });
                    axum::body::Body::from_stream(first.chain(futures_util::stream::pending()))
                }),
            )
            .route(
                "/manifest",
                get(move || async move {
                    let url = format!("http://127.0.0.1:{}/build.zip", own_port.lock().unwrap());
                    format!(
                        r#"{{"builds":{{"v1":{{"time":"2026-01-01T00:00:00Z","server":{{"{rid}":{{"url":"{url}","sha256":"00"}}}}}}}}}}"#
                    )
                }),
            );
        let bound = serve(app).await;
        *port.lock().unwrap() = bound;
        let provider = ManifestUpdateProvider::new(
            format!("http://127.0.0.1:{bound}/manifest")
                .parse()
                .unwrap(),
            None,
        );

        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            stop.cancel();
        });
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider.run_update(
                Some("v0".into()),
                &UpdatePolicy::default(),
                bin.clone(),
                &cancel,
            ),
        )
        .await
        .expect("cancel didn't end the download");
        assert!(matches!(res, Err(UpdateError::Cancelled)), "{res:?}");
        assert!(bin.is_dir() && !dir.path().join("bin.prev").exists());
    }
}
