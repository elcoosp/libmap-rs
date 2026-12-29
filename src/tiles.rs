//! Slippy-map tile URL expansion, NSH capability authorization, bounded LRU cache, and HTTP/file fetcher.

use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use nsh_core::access::Access;
use nsh_core::element::{RefuseConnections, System};
use nsh_core::image::AssetBase;

use crate::error::MapError;
use crate::types::TileCoord;

/// Maximum decoded tile edge size accepted from an external source (guards against decompression bombs).
const MAX_TILE_DIMENSION: u32 = 1024;
/// Maximum encoded tile payload size in bytes (8 MiB).
pub(crate) const MAX_TILE_BYTES: usize = 8 * 1024 * 1024;
/// Default hard in-memory byte budget for [`TileCache`] (128 MiB).
pub const DEFAULT_TILE_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;
/// Maximum HTTP redirects followed per tile request.
#[cfg(not(target_arch = "wasm32"))]
const MAX_REDIRECTS: usize = 3;

/// Decoded straight-RGBA8 map tile ready for compositing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedTile {
    /// Tile pixel width.
    pub width: u32,
    /// Tile pixel height.
    pub height: u32,
    /// Straight (unpremultiplied) 8-bit RGBA pixels, `width * height * 4` bytes.
    pub rgba: Arc<[u8]>,
}

#[derive(Debug)]
struct CacheEntry {
    tile: DecodedTile,
    encoded_png: Option<Arc<[u8]>>,
    data_url: Option<Arc<str>>,
}

impl CacheEntry {
    fn byte_len(&self) -> usize {
        self.tile
            .rgba
            .len()
            .saturating_add(self.encoded_png.as_ref().map_or(0, |b| b.len()))
            .saturating_add(self.data_url.as_ref().map_or(0, |s| s.len()))
    }
}

/// Bounded in-memory LRU cache of decoded map tiles keyed by resolved URL.
#[derive(Debug)]
pub struct TileCache {
    capacity: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<String, CacheEntry>,
    order: VecDeque<String>,
    pinned: HashSet<String>,
    disk_dir: Option<PathBuf>,
}

impl TileCache {
    /// Creates a tile cache with explicit in-memory entry limit `capacity`,
    /// default [`DEFAULT_TILE_CACHE_MAX_BYTES`] memory budget, and optional disk cache directory.
    pub fn new(capacity: usize, disk_dir: Option<PathBuf>) -> Self {
        Self {
            capacity: capacity.max(1),
            max_bytes: DEFAULT_TILE_CACHE_MAX_BYTES,
            total_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
            pinned: HashSet::new(),
            disk_dir,
        }
    }

    /// Configures the hard in-memory byte budget for decoded pixels, encoded bytes, and cached data URLs.
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.max(1);
        self.evict_unpinned_for_budget(self.capacity, 0, None);
        self
    }

    /// Returns the total bytes currently held in memory by cached tiles.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Sets the currently visible tile URLs that must not be evicted from memory.
    pub fn set_pinned(&mut self, urls: HashSet<String>) {
        self.pinned = urls;
        self.evict_unpinned_for_budget(self.capacity, 0, None);
    }

    /// Looks up a cached tile by `url`, refreshing its recency if present in memory or on disk.
    pub fn get(&mut self, url: &str) -> Option<DecodedTile> {
        if let Some(entry) = self.entries.get(url) {
            let tile = entry.tile.clone();
            self.touch(url);
            return Some(tile);
        }
        if let Some(disk_dir) = &self.disk_dir {
            let disk_path = disk_cache_path(disk_dir, url);
            if let Ok(bytes) = read_bounded_file(&disk_path, url)
                && let Ok(tile) = decode_tile_bytes(url, &bytes)
            {
                let _ = self.try_insert_memory(url.to_owned(), tile.clone(), Some(Arc::from(bytes)));
                return Some(tile);
            }
        }
        None
    }

    /// Returns a `data:image/png;base64,...` URI for a cached tile if encoded PNG bytes were stored.
    pub fn get_data_url(&mut self, url: &str) -> Option<Arc<str>> {
        if !self.entries.contains_key(url) {
            let _ = self.get(url)?;
        }
        let encoded = {
            let entry = self.entries.get(url)?;
            if let Some(cached) = &entry.data_url {
                let out = Arc::clone(cached);
                self.touch(url);
                return Some(out);
            }
            entry.encoded_png.as_ref().map(|bytes| encode_png_data_url(bytes))
        }?;
        let added = encoded.len();
        let min_retained = self
            .pinned_bytes_excluding(Some(url))
            .saturating_add(self.entries.get(url).map_or(0, CacheEntry::byte_len));
        if min_retained.saturating_add(added) <= self.max_bytes {
            if self.total_bytes.saturating_add(added) > self.max_bytes {
                self.evict_unpinned_for_budget(self.capacity, added, Some(url));
            }
            if self.total_bytes.saturating_add(added) <= self.max_bytes
                && let Some(entry) = self.entries.get_mut(url)
                && entry.data_url.is_none()
            {
                entry.data_url = Some(Arc::clone(&encoded));
                self.total_bytes = self.total_bytes.saturating_add(added);
            }
        }
        self.touch(url);
        Some(encoded)
    }

    /// Stores a decoded tile in memory (evicting unpinned entries as needed) while enforcing
    /// the hard in-memory byte budget. Returns an error without mutating existing entries when
    /// pinned entries leave insufficient budget for `tile`.
    pub fn try_insert(
        &mut self,
        url: String,
        tile: DecodedTile,
        encoded_bytes: Option<&[u8]>,
    ) -> Result<(), MapError> {
        let encoded_png: Option<Arc<[u8]>> = encoded_bytes.map(Arc::from);
        self.try_insert_memory(url.clone(), tile, encoded_png)?;
        if let (Some(disk_dir), Some(bytes)) = (&self.disk_dir, encoded_bytes)
            && std::fs::create_dir_all(disk_dir).is_ok()
        {
            let path = disk_cache_path(disk_dir, &url);
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        Ok(())
    }

    /// Stores a decoded tile in memory (evicting the oldest unpinned entry if full) and optionally writes encoded bytes to disk.
    pub fn insert(&mut self, url: String, tile: DecodedTile, encoded_bytes: Option<&[u8]>) {
        let _ = self.try_insert(url, tile, encoded_bytes);
    }

    /// Clears all in-memory cached tiles.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.pinned.clear();
        self.total_bytes = 0;
    }

    fn try_insert_memory(
        &mut self,
        url: String,
        tile: DecodedTile,
        encoded_png: Option<Arc<[u8]>>,
    ) -> Result<(), MapError> {
        let entry = CacheEntry {
            tile,
            encoded_png,
            data_url: None,
        };
        let entry_bytes = entry.byte_len();
        let pinned_other = self.pinned_bytes_excluding(Some(&url));
        let min_required = pinned_other.saturating_add(entry_bytes);
        if min_required > self.max_bytes {
            return Err(MapError::TileFetch {
                url,
                message: format!(
                    "tile cache byte budget ({} bytes) exceeded ({} bytes needed)",
                    self.max_bytes, min_required
                ),
            });
        }
        let existing_bytes = self.entries.get(&url).map_or(0, CacheEntry::byte_len);
        let is_existing = self.entries.contains_key(&url);
        let target_len = if is_existing {
            self.capacity
        } else {
            self.capacity.saturating_sub(1)
        };
        let net_growth = entry_bytes.saturating_sub(existing_bytes);

        self.evict_unpinned_for_budget(target_len, net_growth, Some(&url));

        let projected_bytes = self
            .total_bytes
            .saturating_sub(existing_bytes)
            .saturating_add(entry_bytes);
        if projected_bytes > self.max_bytes {
            return Err(MapError::TileFetch {
                url,
                message: format!(
                    "tile cache byte budget ({} bytes) exceeded ({} bytes needed)",
                    self.max_bytes, projected_bytes
                ),
            });
        }

        self.total_bytes = projected_bytes;
        if is_existing {
            self.entries.insert(url.clone(), entry);
            self.touch(&url);
        } else {
            self.order.push_back(url.clone());
            self.entries.insert(url, entry);
        }
        Ok(())
    }

    fn pinned_bytes_excluding(&self, exclude_key: Option<&str>) -> usize {
        self.entries
            .iter()
            .filter(|(key, _)| {
                self.pinned.contains(key.as_str())
                    && exclude_key.is_none_or(|exclude| key.as_str() != exclude)
            })
            .map(|(_, entry)| entry.byte_len())
            .fold(0usize, usize::saturating_add)
    }

    fn evict_unpinned_for_budget(&mut self, max_len: usize, incoming_bytes: usize, keep_key: Option<&str>) {
        while self.entries.len() > max_len || self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes
        {
            let Some(pos) = self.order.iter().position(|key| {
                !self.pinned.contains(key) && keep_key.is_none_or(|keep| key.as_str() != keep)
            }) else {
                break;
            };
            if let Some(evicted_key) = self.order.remove(pos)
                && let Some(evicted) = self.entries.remove(&evicted_key)
            {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.byte_len());
            }
        }
    }

    fn touch(&mut self, url: &str) {
        if let Some(pos) = self.order.iter().position(|entry| entry == url) {
            self.order.remove(pos);
            self.order.push_back(url.to_owned());
        }
    }
}

fn encode_png_data_url(bytes: &[u8]) -> Arc<str> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(22 + bytes.len().div_ceil(3) * 4);
    out.push_str("data:image/png;base64,");
    let (chunks, remainder) = bytes.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        },
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        },
        _ => {},
    }
    Arc::from(out)
}

fn disk_cache_path(dir: &Path, url: &str) -> PathBuf {
    // Deterministic FNV-1a 64-bit key avoids collisions with filesystem path separators.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in url.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    dir.join(format!("tile_{hash:016x}.png"))
}

/// Expands a slippy-map URL template containing `{z}`, `{x}`, `{y}`, and optional `{s}`.
pub fn expand_tile_url(template: &str, coord: TileCoord) -> Result<String, MapError> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err(MapError::InvalidInput("tile URL template must not be empty".to_owned()));
    }
    let subdomains = ["a", "b", "c"];
    let sub_idx = (coord.x.wrapping_add(coord.y) as usize) % subdomains.len();
    let expanded = trimmed
        .replace("{z}", &coord.z.to_string())
        .replace("{x}", &coord.x.to_string())
        .replace("{y}", &coord.y.to_string())
        .replace("{s}", subdomains[sub_idx]);

    if !(expanded.starts_with("http://")
        || expanded.starts_with("https://")
        || expanded.starts_with("file://")
        || expanded.starts_with("asset:/"))
    {
        return Err(MapError::InvalidInput(format!("unsupported tile URL scheme in `{expanded}`")));
    }
    Ok(expanded)
}

/// Verifies that `sys` permits accessing `url` according to NSH network/filesystem capabilities.
pub fn authorize_tile_url(url: &str, sys: &System) -> Result<(), MapError> {
    if url.starts_with("http://") || url.starts_with("https://") {
        let normalized = sys
            .access
            .http_url("GET", url)
            .ok_or_else(|| MapError::AccessDenied {
                permission: "network",
                resource: url.to_owned(),
                message: format!("network capability does not allow GET {url}"),
            })?;
        check_connection_policy(&normalized, sys.refuse_connections.as_ref())?;
        return Ok(());
    }

    if url.starts_with("file://") {
        let local_path = file_url_to_local_path(url)?;
        resolve_readable_file(url, &local_path, sys)?;
        return Ok(());
    }

    if let Some(asset_rel) = url.strip_prefix("asset:/") {
        let asset_path = strip_uri_query_fragment(url);
        if !nsh_core::access::is_inside_assets(asset_path) {
            return Err(MapError::AccessDenied {
                permission: "fs",
                resource: url.to_owned(),
                message: format!("asset URI escapes bundled directory: {url}"),
            });
        }
        if !sys.access.allows_http("GET", url) {
            return Err(MapError::AccessDenied {
                permission: "network",
                resource: url.to_owned(),
                message: format!("asset access denied for {url}"),
            });
        }
        if let Some(AssetBase::Http(base_url)) = &sys.asset_base {
            let rel = asset_rel.trim_start_matches('/');
            let resolved = format!("{}/{rel}", base_url.trim_end_matches('/'));
            let normalized = sys
                .access
                .http_url("GET", &resolved)
                .ok_or_else(|| MapError::AccessDenied {
                    permission: "network",
                    resource: resolved.clone(),
                    message: format!("network capability does not allow GET {resolved}"),
                })?;
            check_connection_policy(&normalized, sys.refuse_connections.as_ref())?;
        }
        return Ok(());
    }

    Err(MapError::InvalidInput(format!("unsupported tile URL scheme in `{url}`")))
}

/// Fetches and decodes one tile after pre-validating `sys` on the caller thread,
/// returning raw encoded bytes alongside decoded RGBA8.
pub fn fetch_tile_bytes_and_decode(
    url: &str,
    sys: &System,
    timeout_ms: u64,
) -> Result<(DecodedTile, Vec<u8>), MapError> {
    let resolved_file = authorize_and_resolve_tile(url, sys)?;
    fetch_authorized_tile_with_policy(
        url,
        Arc::clone(&sys.access),
        sys.refuse_connections.as_ref(),
        sys.asset_base.clone(),
        resolved_file,
        timeout_ms,
    )
}

/// Resolved, capability-authorized tile target for component tile loading.
pub(crate) enum AuthorizedTileTarget {
    /// Fetch via NSH `element::fetch` using a WHATWG-normalized HTTP(S) URL.
    Http(String),
    /// Fetch via NSH `element::fetch` using an opaque `asset:/` URI when no `AssetBase` was injected.
    OpaqueAsset(String),
    /// Read bounded local regular file resolved via `System::readable_file`.
    LocalFile(PathBuf),
    /// Read bounded contained asset directly from host-injected `AssetBase::Directory` / `Directories`.
    ContainedAsset { dirs: Vec<PathBuf>, rel: String },
}

/// Authorizes `url` against `sys` on the engine thread and resolves the concrete fetch target.
pub(crate) fn authorize_component_tile(url: &str, sys: &System) -> Result<AuthorizedTileTarget, MapError> {
    if url.starts_with("http://") || url.starts_with("https://") {
        let normalized = sys
            .access
            .http_url("GET", url)
            .ok_or_else(|| MapError::AccessDenied {
                permission: "network",
                resource: url.to_owned(),
                message: format!("network capability does not allow GET {url}"),
            })?
            .into_owned();
        check_connection_policy(&normalized, sys.refuse_connections.as_ref())?;
        return Ok(AuthorizedTileTarget::Http(normalized));
    }

    if url.starts_with("file://") {
        let local_path = file_url_to_local_path(url)?;
        let resolved = resolve_readable_file(url, &local_path, sys)?;
        return Ok(AuthorizedTileTarget::LocalFile(resolved));
    }

    if let Some(asset_rel) = url.strip_prefix("asset:/") {
        let asset_path = strip_uri_query_fragment(url);
        if !nsh_core::access::is_inside_assets(asset_path) {
            return Err(MapError::AccessDenied {
                permission: "fs",
                resource: url.to_owned(),
                message: format!("asset URI escapes bundled directory: {url}"),
            });
        }
        if !sys.access.allows_http("GET", url) {
            return Err(MapError::AccessDenied {
                permission: "network",
                resource: url.to_owned(),
                message: format!("asset access denied for {url}"),
            });
        }
        let rel = asset_rel.trim_start_matches('/');
        let file_rel = strip_uri_query_fragment(rel);
        return match &sys.asset_base {
            Some(AssetBase::Http(base_url)) => {
                let resolved = format!("{}/{rel}", base_url.trim_end_matches('/'));
                let normalized = sys
                    .access
                    .http_url("GET", &resolved)
                    .ok_or_else(|| MapError::AccessDenied {
                        permission: "network",
                        resource: resolved.clone(),
                        message: format!("network capability does not allow GET {resolved}"),
                    })?
                    .into_owned();
                check_connection_policy(&normalized, sys.refuse_connections.as_ref())?;
                Ok(AuthorizedTileTarget::Http(normalized))
            },
            Some(AssetBase::Directory(dir)) => Ok(AuthorizedTileTarget::ContainedAsset {
                dirs: vec![dir.clone()],
                rel: file_rel.to_owned(),
            }),
            Some(AssetBase::Directories(dirs)) => Ok(AuthorizedTileTarget::ContainedAsset {
                dirs: dirs.clone(),
                rel: file_rel.to_owned(),
            }),
            None => Ok(AuthorizedTileTarget::OpaqueAsset(url.to_owned())),
        };
    }

    Err(MapError::InvalidInput(format!("unsupported tile URL scheme in `{url}`")))
}

/// Authorizes `url` against `sys` on the engine thread, resolving any `file://` path.
pub fn authorize_and_resolve_tile(url: &str, sys: &System) -> Result<Option<PathBuf>, MapError> {
    if url.starts_with("file://") {
        let local_path = file_url_to_local_path(url)?;
        return Ok(Some(resolve_readable_file(url, &local_path, sys)?));
    }
    authorize_tile_url(url, sys)?;
    Ok(None)
}

fn strip_uri_query_fragment(uri: &str) -> &str {
    uri.split(['?', '#']).next().unwrap_or(uri)
}

#[cfg(not(target_arch = "wasm32"))]
fn file_url_to_local_path(url: &str) -> Result<String, MapError> {
    let rest = url
        .strip_prefix("file://")
        .ok_or_else(|| MapError::InvalidInput(format!("expected file:// URL, got `{url}`")))?;
    if rest.starts_with("${") {
        let Some(end_brace) = rest.find('}') else {
            return Err(MapError::InvalidInput(format!("unterminated placeholder in file URL `{url}`")));
        };
        let placeholder = &rest[..=end_brace];
        let suffix = strip_uri_query_fragment(&rest[end_brace + 1..]);
        let decoded_suffix = percent_decode_utf8(suffix, url)?;
        return Ok(format!("{placeholder}{decoded_suffix}"));
    }
    let parsed = url::Url::parse(url)
        .map_err(|err| MapError::InvalidInput(format!("invalid file URL `{url}`: {err}")))?;
    let path = parsed
        .to_file_path()
        .map_err(|()| MapError::InvalidInput(format!("invalid local file URL `{url}`")))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| MapError::InvalidInput(format!("non-UTF-8 file path in `{url}`")))
}

#[cfg(not(target_arch = "wasm32"))]
fn percent_decode_utf8(input: &str, url: &str) -> Result<String, MapError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return Err(MapError::InvalidInput(format!("NUL byte in file URL path `{url}`")));
            }
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| MapError::InvalidInput(format!("non-UTF-8 file path in `{url}`")))
}

#[cfg(not(target_arch = "wasm32"))]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(target_arch = "wasm32")]
fn file_url_to_local_path(url: &str) -> Result<String, MapError> {
    Err(MapError::InvalidInput(format!(
        "local file:// tile URLs are not supported on wasm32: `{url}`"
    )))
}

#[cfg(unix)]
const fn unix_open_flags() -> i32 {
    libc::O_NONBLOCK | libc::O_NOFOLLOW
}

#[cfg(unix)]
fn is_symlink_loop_error(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// Reads at most `MAX_TILE_BYTES` from a local regular file using non-blocking no-follow open
/// flags, rejecting leaf symlinks, non-regular files (e.g. FIFOs), and oversized payloads.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_bounded_file(path: &Path, url: &str) -> Result<Vec<u8>, MapError> {
    read_bounded_file_verified(path, url, None)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_bounded_file_verified(
    path: &Path,
    url: &str,
    verify_root: Option<&Path>,
) -> Result<Vec<u8>, MapError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(unix_open_flags());
    #[cfg(windows)]
    opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);

    let file = opts.open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            MapError::NotFound(format!("tile file not found: {url}"))
        } else {
            #[cfg(unix)]
            if is_symlink_loop_error(&err) {
                return MapError::AccessDenied {
                    permission: "fs",
                    resource: url.to_owned(),
                    message: format!("refusing symlink leaf at tile path: {url}"),
                };
            }
            MapError::Io(err)
        }
    })?;

    let fd_meta = file.metadata()?;
    #[cfg(windows)]
    if (fd_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(MapError::AccessDenied {
            permission: "fs",
            resource: url.to_owned(),
            message: format!("refusing reparse point at tile path: {url}"),
        });
    }
    if !fd_meta.is_file() {
        return Err(MapError::InvalidInput(format!("tile path is not a regular file: {url}")));
    }

    if let Some(canon_root) = verify_root {
        let recheck = path.canonicalize().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                MapError::NotFound(format!("asset not found: {url}"))
            } else {
                MapError::Io(err)
            }
        })?;
        if !recheck.starts_with(canon_root) {
            return Err(MapError::AccessDenied {
                permission: "fs",
                resource: url.to_owned(),
                message: format!("asset path escaped base directory during read: {url}"),
            });
        }
        #[cfg(unix)]
        {
            let path_meta = std::fs::symlink_metadata(&recheck).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    MapError::NotFound(format!("asset not found: {url}"))
                } else {
                    MapError::Io(err)
                }
            })?;
            if path_meta.dev() != fd_meta.dev() || path_meta.ino() != fd_meta.ino() {
                return Err(MapError::AccessDenied {
                    permission: "fs",
                    resource: url.to_owned(),
                    message: format!("asset file changed identity during open: {url}"),
                });
            }
        }
    } else {
        #[cfg(unix)]
        {
            let path_meta = std::fs::symlink_metadata(path).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    MapError::NotFound(format!("tile file not found: {url}"))
                } else {
                    MapError::Io(err)
                }
            })?;
            if path_meta.file_type().is_symlink()
                || path_meta.dev() != fd_meta.dev()
                || path_meta.ino() != fd_meta.ino()
            {
                return Err(MapError::AccessDenied {
                    permission: "fs",
                    resource: url.to_owned(),
                    message: format!("tile file changed identity during open: {url}"),
                });
            }
        }
    }

    let limit = (MAX_TILE_BYTES as u64) + 1;
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf)?;
    if buf.len() > MAX_TILE_BYTES {
        return Err(MapError::TileFetch {
            url: url.to_owned(),
            message: format!("tile payload exceeds {MAX_TILE_BYTES} byte limit"),
        });
    }
    Ok(buf)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn read_bounded_file(_path: &Path, url: &str) -> Result<Vec<u8>, MapError> {
    Err(MapError::InvalidInput(format!(
        "local file reads are not supported on wasm32: `{url}`"
    )))
}

fn resolve_readable_file(url: &str, file_path: &str, sys: &System) -> Result<PathBuf, MapError> {
    sys.readable_file(file_path).map_err(|err| match err.code() {
        Some("ENOENT") => MapError::NotFound(err.message().to_owned()),
        Some(code) if code == nsh_core::element::codes::ACCESS_DENIED || code == "EACCES" => {
            MapError::AccessDenied {
                permission: "fs",
                resource: url.to_owned(),
                message: err.message().to_owned(),
            }
        },
        Some("EISDIR" | "EINVAL") => MapError::InvalidInput(err.message().to_owned()),
        _ => MapError::TileFetch {
            url: url.to_owned(),
            message: err.message().to_owned(),
        },
    })
}

fn check_connection_policy(url: &str, refuse: Option<&RefuseConnections>) -> Result<(), MapError> {
    if let Some(refuse_fn) = refuse {
        let err = refuse_fn(url);
        return Err(MapError::AccessDenied {
            permission: "network",
            resource: url.to_owned(),
            message: err.message().to_owned(),
        });
    }
    Ok(())
}

/// Executes a pre-authorized tile fetch using `Send + Sync` capability state (`Arc<Access>`).
pub fn fetch_authorized_tile(
    url: &str,
    access: Arc<Access>,
    asset_base: Option<AssetBase>,
    resolved_file: Option<PathBuf>,
    timeout_ms: u64,
) -> Result<(DecodedTile, Vec<u8>), MapError> {
    fetch_authorized_tile_with_policy(url, access, None, asset_base, resolved_file, timeout_ms)
}

fn fetch_authorized_tile_with_policy(
    url: &str,
    access: Arc<Access>,
    refuse_connections: Option<&RefuseConnections>,
    asset_base: Option<AssetBase>,
    resolved_file: Option<PathBuf>,
    timeout_ms: u64,
) -> Result<(DecodedTile, Vec<u8>), MapError> {
    if let Some(resolved) = resolved_file {
        let bytes = read_bounded_file(&resolved, url)?;
        let tile = decode_tile_bytes(url, &bytes)?;
        return Ok((tile, bytes));
    }

    if let Some(asset_rel) = url.strip_prefix("asset:/") {
        let asset_path = strip_uri_query_fragment(url);
        if !nsh_core::access::is_inside_assets(asset_path) {
            return Err(MapError::AccessDenied {
                permission: "fs",
                resource: url.to_owned(),
                message: format!("asset URI escapes bundled directory: {url}"),
            });
        }
        let rel = asset_rel.trim_start_matches('/');
        let file_rel = strip_uri_query_fragment(rel);
        if let Some(base) = &asset_base {
            match base {
                AssetBase::Directory(dir) => {
                    let bytes = read_contained_asset(dir, file_rel, url)?;
                    let tile = decode_tile_bytes(url, &bytes)?;
                    return Ok((tile, bytes));
                },
                AssetBase::Directories(dirs) => {
                    for dir in dirs {
                        match read_contained_asset(dir, file_rel, url) {
                            Ok(bytes) => {
                                let tile = decode_tile_bytes(url, &bytes)?;
                                return Ok((tile, bytes));
                            },
                            Err(MapError::NotFound(_)) => continue,
                            Err(err) => return Err(err),
                        }
                    }
                    return Err(MapError::NotFound(format!("asset not found: {url}")));
                },
                AssetBase::Http(base_url) => {
                    let resolved = format!("{}/{rel}", base_url.trim_end_matches('/'));
                    return fetch_http_tile(&resolved, &access, refuse_connections, timeout_ms);
                },
            }
        }
        return Err(MapError::NotFound(format!("asset base unavailable for {url}")));
    }

    fetch_http_tile(url, &access, refuse_connections, timeout_ms)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_contained_asset_from_dirs(
    dirs: &[PathBuf],
    rel: &str,
    url: &str,
) -> Result<Vec<u8>, MapError> {
    for dir in dirs {
        match read_contained_asset(dir, rel, url) {
            Ok(bytes) => return Ok(bytes),
            Err(MapError::NotFound(_)) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(MapError::NotFound(format!("asset not found: {url}")))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn read_contained_asset_from_dirs(
    _dirs: &[PathBuf],
    _rel: &str,
    url: &str,
) -> Result<Vec<u8>, MapError> {
    Err(MapError::InvalidInput(format!(
        "local directory asset reads are not supported on wasm32: `{url}`"
    )))
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_contained_asset_path(
    base_dir: &std::path::Path,
    rel: &str,
    url: &str,
) -> Result<(PathBuf, PathBuf), MapError> {
    let canon_base = base_dir.canonicalize().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            MapError::NotFound(format!("asset base unavailable for {url}"))
        } else {
            MapError::Io(err)
        }
    })?;
    let mut candidate = canon_base.clone();
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || segment.contains(['\\', '\0', ':']) {
            return Err(MapError::AccessDenied {
                permission: "fs",
                resource: url.to_owned(),
                message: format!("asset path escapes base directory: {url}"),
            });
        }
        candidate.push(segment);
    }
    let canon_candidate = candidate.canonicalize().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            MapError::NotFound(format!("asset not found: {url}"))
        } else {
            MapError::Io(err)
        }
    })?;
    if !canon_candidate.starts_with(&canon_base) {
        return Err(MapError::AccessDenied {
            permission: "fs",
            resource: url.to_owned(),
            message: format!("asset path escapes base directory: {url}"),
        });
    }
    Ok((canon_base, canon_candidate))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_contained_asset(base_dir: &std::path::Path, rel: &str, url: &str) -> Result<Vec<u8>, MapError> {
    let (canon_base, canon_candidate) = resolve_contained_asset_path(base_dir, rel, url)?;
    read_bounded_file_verified(&canon_candidate, url, Some(&canon_base))
}

#[cfg(target_arch = "wasm32")]
fn read_contained_asset(_base_dir: &std::path::Path, _rel: &str, url: &str) -> Result<Vec<u8>, MapError> {
    Err(MapError::InvalidInput(format!(
        "local directory asset reads are not supported on wasm32: `{url}`"
    )))
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_http_tile(
    initial_url: &str,
    access: &Access,
    refuse_connections: Option<&RefuseConnections>,
    timeout_ms: u64,
) -> Result<(DecodedTile, Vec<u8>), MapError> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_millis(timeout_ms.max(1))))
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    let agent: ureq::Agent = config.into();

    let mut current_url = initial_url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        let normalized = access
            .http_url("GET", &current_url)
            .ok_or_else(|| MapError::AccessDenied {
                permission: "network",
                resource: current_url.clone(),
                message: format!("network capability does not allow GET {current_url}"),
            })?
            .into_owned();
        check_connection_policy(&normalized, refuse_connections)?;
        current_url = normalized;
        let mut resp = agent
            .get(&current_url)
            .call()
            .map_err(|err| MapError::TileFetch {
                url: current_url.clone(),
                message: err.to_string(),
            })?;
        let status = resp.status().as_u16();
        if (300..=399).contains(&status) {
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(MapError::TileFetch {
                    url: current_url,
                    message: format!("HTTP {status} redirect missing Location header"),
                });
            };
            current_url = resolve_redirect_url(&current_url, loc)?;
            continue;
        }
        if !(200..=299).contains(&status) {
            return Err(MapError::TileFetch {
                url: current_url,
                message: format!("HTTP status {status}"),
            });
        }
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(MAX_TILE_BYTES as u64)
            .read_to_vec()
            .map_err(|err| MapError::TileFetch {
                url: current_url.clone(),
                message: err.to_string(),
            })?;
        let tile = decode_tile_bytes(&current_url, &bytes)?;
        return Ok((tile, bytes));
    }

    Err(MapError::TileFetch {
        url: initial_url.to_owned(),
        message: "exceeded maximum redirect count".to_owned(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_redirect_url(base: &str, location: &str) -> Result<String, MapError> {
    let base_url = url::Url::parse(base).map_err(|err| MapError::TileFetch {
        url: base.to_owned(),
        message: format!("malformed base URL: {err}"),
    })?;
    let resolved = base_url.join(location).map_err(|err| MapError::TileFetch {
        url: base.to_owned(),
        message: format!("invalid redirect `{location}`: {err}"),
    })?;
    if !matches!(resolved.scheme(), "http" | "https") {
        return Err(MapError::TileFetch {
            url: base.to_owned(),
            message: format!("unsupported redirect scheme `{}`", resolved.scheme()),
        });
    }
    Ok(resolved.into())
}

#[cfg(target_arch = "wasm32")]
fn fetch_http_tile(
    initial_url: &str,
    _access: &Access,
    _refuse_connections: Option<&RefuseConnections>,
    _timeout_ms: u64,
) -> Result<(DecodedTile, Vec<u8>), MapError> {
    Err(MapError::TileFetch {
        url: initial_url.to_owned(),
        message: "synchronous HTTP tile snapshots are not supported on wasm32; use MapView".to_owned(),
    })
}

/// Decodes PNG bytes into a validated straight-RGBA8 [`DecodedTile`].
pub fn decode_tile_bytes(url: &str, bytes: &[u8]) -> Result<DecodedTile, MapError> {
    if bytes.len() > MAX_TILE_BYTES {
        return Err(MapError::TileFetch {
            url: url.to_owned(),
            message: format!("tile payload exceeds {MAX_TILE_BYTES} byte limit"),
        });
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| MapError::TileFetch {
            url: url.to_owned(),
            message: format!("failed to detect tile image format: {err}"),
        })?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_TILE_DIMENSION);
    limits.max_image_height = Some(MAX_TILE_DIMENSION);
    limits.max_alloc = Some(u64::from(MAX_TILE_DIMENSION) * u64::from(MAX_TILE_DIMENSION) * 8);
    reader.limits(limits);
    let img = reader.decode().map_err(|err| MapError::TileFetch {
        url: url.to_owned(),
        message: format!("failed to decode tile image: {err}"),
    })?;
    let width = img.width();
    let height = img.height();
    if width == 0 || height == 0 || width > MAX_TILE_DIMENSION || height > MAX_TILE_DIMENSION {
        return Err(MapError::TileFetch {
            url: url.to_owned(),
            message: format!("tile dimensions {width}x{height} out of bounds"),
        });
    }
    let rgba = img.to_rgba8().into_raw();
    Ok(DecodedTile {
        width,
        height,
        rgba: Arc::from(rgba),
    })
}
