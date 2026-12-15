use crate::{
    config::{atomic_write, read_bounded},
    core::distribution::parse_version,
    error::{Error, Result},
    updater::archive::{ZIP_LIMIT, check_digest, hash_reader},
};
use reqwest::{Client, Response, StatusCode, Url, redirect};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const REPO: &str = "https://api.github.com/repos/Flowseal/zapret-discord-youtube/releases";
pub const RELEASES: &str = "https://github.com/Flowseal/zapret-discord-youtube/releases";
const METADATA_LIMIT: u64 = 4 * 1024 * 1024;
const RELEASE_DOWNLOAD_PATH: &str = "/Flowseal/zapret-discord-youtube/releases/download/";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub checked_at: u64,
    pub releases: Vec<Release>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub published_at: Option<String>,
    pub body: Option<String>,
    pub prerelease: bool,
    pub draft: bool,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    pub digest: Option<String>,
}

impl Asset {
    pub fn is_zip(&self) -> bool {
        self.size <= ZIP_LIMIT
            && self.size > 0
            && self.name.to_ascii_lowercase().ends_with(".zip")
            && self
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    }

    fn download_url(&self, release: &Release) -> Result<Url> {
        let url = Url::parse(&self.browser_download_url)
            .map_err(|error| Error::invalid(error.to_string()))?;
        if !self.is_zip()
            || url.scheme() != "https"
            || url.host_str() != Some("github.com")
            || url.path() != format!("{RELEASE_DOWNLOAD_PATH}{}/{}", release.tag_name, self.name)
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::invalid(
                "Release asset URL is outside the official repository",
            ));
        }
        Ok(url)
    }
}

impl Catalog {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = read_bounded(path, METADATA_LIMIT)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn select(&self, prereleases: bool) -> impl Iterator<Item = &Release> {
        self.releases
            .iter()
            .filter(move |release| !release.draft && (prereleases || !release.prerelease))
    }

    pub fn latest(&self, prereleases: bool) -> Option<&Release> {
        self.select(prereleases).next()
    }

    pub fn matching_asset(&self, file: &Path) -> Option<&Asset> {
        let name = file.file_name()?.to_str()?;
        self.releases
            .iter()
            .flat_map(|release| &release.assets)
            .find(|asset| asset.is_zip() && asset.name.eq_ignore_ascii_case(name))
    }
}

pub struct GitHub {
    client: Client,
    runtime: tokio::runtime::Runtime,
}

impl GitHub {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .user_agent(concat!("ZapretManager/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(75))
            .redirect(redirect::Policy::custom(|attempt| {
                let url = attempt.url();
                if attempt.previous().len() < 5
                    && url.scheme() == "https"
                    && matches!(
                        url.host_str(),
                        Some(
                            "release-assets.githubusercontent.com"
                                | "objects.githubusercontent.com"
                                | "github.com"
                                | "api.github.com"
                                | "raw.githubusercontent.com"
                        )
                    )
                {
                    attempt.follow()
                } else {
                    attempt.error("Unexpected GitHub redirect")
                }
            }))
            .build()?;
        Ok(Self {
            client,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        })
    }

    pub fn fetch(&self, path: &Path) -> Result<Catalog> {
        let catalog = self.runtime.block_on(async {
            let latest: Release = self.json(&format!("{REPO}/latest")).await?;
            let mut releases: Vec<Release> = self.json(&format!("{REPO}?per_page=24")).await?;
            releases.retain(|release| {
                !release.draft
                    && release.tag_name != latest.tag_name
                    && parse_version(&release.tag_name).is_ok()
            });
            parse_version(&latest.tag_name)?;
            releases.push(latest);
            releases.sort_by_cached_key(|release| {
                std::cmp::Reverse(parse_version(&release.tag_name).ok())
            });
            Ok::<_, Error>(Catalog {
                checked_at: now(),
                releases,
            })
        })?;
        atomic_write(path, &serde_json::to_vec(&catalog)?)?;
        Ok(catalog)
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        let response = self
            .client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await?;
        bounded_response(status(response)?, METADATA_LIMIT)
            .await
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(Error::from))
    }

    pub fn download(
        &self,
        release: &Release,
        asset: &Asset,
        directory: &Path,
        cancelled: &AtomicBool,
        mut progress: impl FnMut(f32),
    ) -> Result<tempfile::NamedTempFile> {
        let url = asset.download_url(release)?;
        let mut output = tempfile::Builder::new()
            .prefix("zapret-download-")
            .suffix(".zip")
            .tempfile_in(directory)?;
        self.runtime.block_on(async {
            let mut response = cancellable(self.client.get(url).send(), cancelled).await?;
            response = status(response)?;
            if response
                .content_length()
                .is_some_and(|length| length != asset.size)
            {
                return Err(Error::invalid(
                    "Download size differs from GitHub release metadata",
                ));
            }
            let mut received = 0u64;
            while let Some(chunk) = cancellable(response.chunk(), cancelled).await? {
                received += chunk.len() as u64;
                if received > asset.size || received > ZIP_LIMIT {
                    return Err(Error::invalid("Download exceeded the expected size"));
                }
                output.write_all(&chunk)?;
                progress(received as f32 / asset.size as f32);
            }
            if received != asset.size {
                return Err(Error::invalid("Download is truncated"));
            }
            output.as_file_mut().sync_all()?;
            if let Some(digest) = &asset.digest {
                check_digest(digest, &hash_reader(output.as_file_mut())?)?;
            }
            Ok(output)
        })
    }

    pub fn ipset(&self) -> Result<Vec<u8>> {
        const URL: &str = "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/refs/heads/main/.service/ipset-service.txt";
        self.runtime.block_on(async {
            bounded_response(status(self.client.get(URL).send().await?)?, 4 * 1024 * 1024).await
        })
    }
}

async fn cancellable<T>(
    operation: impl Future<Output = reqwest::Result<T>>,
    cancelled: &AtomicBool,
) -> Result<T> {
    let mut operation = std::pin::pin!(operation);
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::invalid("Download cancelled"));
        }
        if let Ok(result) = tokio::time::timeout(Duration::from_millis(150), &mut operation).await {
            return Ok(result?);
        }
    }
}

fn status(response: Response) -> Result<Response> {
    if matches!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
    ) {
        let reset = response
            .headers()
            .get("x-ratelimit-reset")
            .and_then(|header| header.to_str().ok())
            .unwrap_or("?");
        return Err(Error::invalid(format!(
            "GitHub rate limit or access restriction (reset: {reset})"
        )));
    }
    Ok(response.error_for_status()?)
}

async fn bounded_response(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(Error::invalid("GitHub response exceeds the size limit"));
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if (data.len() + chunk.len()) as u64 > limit {
            return Err(Error::invalid("GitHub response exceeds the size limit"));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

pub fn default_cache(root: &Path) -> PathBuf {
    root.join("cache/releases.json")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_release_assets_and_rejects_an_unofficial_url() {
        let release: Release = serde_json::from_str(r#"{
          "tag_name":"2.0.0","published_at":"2026-12-03T11:34:31Z","body":"Release notes",
          "prerelease":false,"draft":false,"assets":[{"name":"zapret.zip","size":12,
          "browser_download_url":"https://github.com/Flowseal/zapret-discord-youtube/releases/download/2.0.0/zapret.zip",
          "digest":"sha256:example"}]}"#).unwrap();
        assert!(release.assets[0].download_url(&release).is_ok());
        let mut altered = release.assets[0].clone();
        altered.browser_download_url = "https://example.test/zapret.zip".into();
        assert!(altered.download_url(&release).is_err());
        assert_eq!(
            release.published_at.as_deref(),
            Some("2026-12-03T11:34:31Z")
        );
    }

    #[test]
    #[ignore = "makes a read-only request to the official GitHub Releases API"]
    fn official_release_download() {
        let directory = tempfile::tempdir().unwrap();
        let github = GitHub::new().unwrap();
        let cache = directory.path().join("releases.json");
        let catalog = github.fetch(&cache).unwrap();
        let release = catalog.latest(false).unwrap();
        let asset = release.assets.iter().find(|asset| asset.is_zip()).unwrap();
        let download = github
            .download(
                release,
                asset,
                directory.path(),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(download.as_file().metadata().unwrap().len(), asset.size);
        assert_eq!(
            Catalog::load(&cache)
                .unwrap()
                .latest(false)
                .unwrap()
                .tag_name,
            release.tag_name
        );
    }
}
