//! Portable Markdown archives; all inventory checks precede extraction or effects.
use super::*;
use std::collections::BTreeMap;
pub const MAX_COMPRESSED: usize = 128 * 1024 * 1024;
pub const MAX_EXPANDED: u64 = 256 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 5000;
pub const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
pub fn safe_entry(name: &str) -> AppResult<()> {
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    blinko_core::ports::storage::StorageKey::parse(trimmed)?;
    Ok(())
}
/// Bound and validate the raw directory before ZipArchive allocates or folds
/// duplicate names into its IndexMap. ZIP64/multidisk are unnecessary at our quotas.
fn central_inventory(bytes: &[u8]) -> AppResult<usize> {
    fn u16_at(b: &[u8], p: usize) -> AppResult<u16> {
        let v = b
            .get(p..p + 2)
            .ok_or_else(|| invalid("truncated ZIP directory"))?;
        Ok(u16::from_le_bytes([v[0], v[1]]))
    }
    fn u32_at(b: &[u8], p: usize) -> AppResult<u32> {
        let v = b
            .get(p..p + 4)
            .ok_or_else(|| invalid("truncated ZIP directory"))?;
        Ok(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
    }
    let first = bytes.len().saturating_sub(65557);
    let end = (first..bytes.len().saturating_sub(21))
        .rev()
        .find(|p| {
            bytes.get(*p..*p + 4) == Some(b"PK\x05\x06")
                && u16_at(bytes, *p + 20).is_ok_and(|n| *p + 22 + n as usize == bytes.len())
        })
        .ok_or_else(|| invalid("ZIP end directory unavailable"))?;
    let count = u16_at(bytes, end + 10)? as usize;
    if count > MAX_ENTRIES
        || count != u16_at(bytes, end + 8)? as usize
        || u16_at(bytes, end + 4)? != 0
        || u16_at(bytes, end + 6)? != 0
    {
        return Err(invalid("ZIP exceeds 5000 entries or uses multidisk/ZIP64"));
    }
    let mut offset = u32_at(bytes, end + 16)? as usize;
    let central_size = u32_at(bytes, end + 12)? as usize;
    if offset.checked_add(central_size) != Some(end) {
        return Err(invalid("unsupported or damaged ZIP directory layout"));
    }
    let mut names = std::collections::BTreeSet::new();
    let mut files = std::collections::BTreeSet::new();
    for _ in 0..count {
        if bytes.get(offset..offset + 4) != Some(b"PK\x01\x02") {
            return Err(invalid("invalid ZIP central entry"));
        }
        let flags = u16_at(bytes, offset + 8)?;
        let name_len = u16_at(bytes, offset + 28)? as usize;
        let extra = u16_at(bytes, offset + 30)? as usize;
        let comment = u16_at(bytes, offset + 32)? as usize;
        let name_bytes = bytes
            .get(offset + 46..offset + 46 + name_len)
            .ok_or_else(|| invalid("truncated ZIP name"))?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| invalid("ZIP entry names must be UTF-8"))?;
        safe_entry(name)?;
        if !names.insert(name.trim_end_matches('/').to_owned())
            || flags & 1 != 0
            || u32_at(bytes, offset + 38)? >> 16 & 0o170000 == 0o120000
        {
            return Err(invalid("duplicate, encrypted or symbolic ZIP entry"));
        }
        if !name.ends_with('/') {
            files.insert(name.to_owned());
        }
        let local = u32_at(bytes, offset + 42)? as usize;
        if local >= end
            || bytes.get(local..local + 4) != Some(b"PK\x03\x04")
            || u16_at(bytes, local + 6)? != flags
            || u16_at(bytes, local + 26)? as usize != name_len
            || bytes.get(local + 30..local + 30 + name_len) != Some(name_bytes)
        {
            return Err(invalid("ambiguous ZIP local/central header"));
        }
        offset = offset
            .checked_add(46 + name_len + extra + comment)
            .ok_or_else(|| invalid("ZIP directory overflow"))?;
        if offset > end {
            return Err(invalid("truncated ZIP directory"));
        }
    }
    if offset != end {
        return Err(invalid("ZIP entry count mismatch"));
    }
    for name in &names {
        let mut prefix = String::new();
        for part in name
            .split('/')
            .take(name.split('/').count().saturating_sub(1))
        {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if files.contains(&prefix) {
                return Err(invalid("ambiguous file/directory ZIP path"));
            }
        }
    }
    Ok(count)
}
pub fn inventory(bytes: &[u8], object_limit: u64) -> AppResult<BTreeMap<String, Vec<u8>>> {
    use std::io::Read;
    if bytes.len() > MAX_COMPRESSED {
        return Err(invalid("ZIP compressed size exceeds 128 MiB"));
    }
    let directory_count = central_inventory(bytes)?;
    let mut zip =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| invalid("invalid ZIP"))?;
    if zip.len() > MAX_ENTRIES || zip.len() != directory_count {
        return Err(invalid("ZIP exceeds 5000 entries"));
    }
    let mut total = 0u64;
    let mut names = std::collections::BTreeSet::new();
    // Validate central inventory before allocating any expanded content.
    for index in 0..zip.len() {
        let file = zip
            .by_index(index)
            .map_err(|_| invalid("encrypted or unreadable ZIP entry"))?;
        let name = file.name();
        safe_entry(name)?;
        if !names.insert(name.trim_end_matches('/').to_owned())
            || file.encrypted()
            || file.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
        {
            return Err(invalid("duplicate, encrypted or symbolic ZIP entry"));
        }
        total = total
            .checked_add(file.size())
            .ok_or_else(|| invalid("ZIP size overflow"))?;
        if total > MAX_EXPANDED
            || file.size() > file.compressed_size().saturating_mul(100)
            || (!file.is_dir()
                && !name.to_ascii_lowercase().ends_with(".md")
                && name != "manifest.json"
                && file.size() > object_limit)
        {
            return Err(invalid("ZIP exceeds expanded, ratio or attachment limits"));
        }
        if (name.to_ascii_lowercase().ends_with(".md")
            && file.size() > markdown::MAX_MARKDOWN as u64)
            || (name == "manifest.json" && file.size() > MAX_MANIFEST)
        {
            return Err(invalid("ZIP Markdown or manifest exceeds limit"));
        }
    }
    let mut files = BTreeMap::new();
    let mut expanded = 0u64;
    for index in 0..zip.len() {
        let mut file = zip
            .by_index(index)
            .map_err(|_| invalid("unreadable ZIP entry"))?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().to_owned();
        let declared = file.size();
        let per_entry = if name.to_ascii_lowercase().ends_with(".md") {
            markdown::MAX_MARKDOWN as u64
        } else if name == "manifest.json" {
            MAX_MANIFEST
        } else {
            object_limit
        };
        let allowance = declared
            .min(per_entry)
            .min(file.compressed_size().saturating_mul(100))
            .min(MAX_EXPANDED.saturating_sub(expanded));
        // The declared directory size is untrusted: the decompressor can yield
        // more. Read just one sentinel beyond the smallest permitted bound.
        let mut data = Vec::with_capacity(allowance as usize + 1);
        (&mut file)
            .take(allowance + 1)
            .read_to_end(&mut data)
            .map_err(|_| invalid("damaged ZIP entry or checksum"))?;
        if data.len() as u64 > allowance {
            return Err(invalid(
                "ZIP entry expands beyond declared size or byte/ratio limits",
            ));
        }
        if data.len() as u64 != declared {
            return Err(invalid("ZIP entry size mismatch"));
        }
        expanded += data.len() as u64;
        files.insert(name, data);
    }
    Ok(files)
}
/// URI destinations are decoded once; ZIP entry names remain literal. A link may
/// traverse its own directory but must remain below the archive root.
pub fn resolve(note: &str, dest: &str) -> AppResult<Option<String>> {
    if dest.starts_with('#')
        || dest.starts_with("https://")
        || dest.starts_with("http://")
        || dest.starts_with("mailto:")
    {
        return Ok(None);
    }
    let (raw, _) = destination_parts(dest);
    if raw.starts_with('/') || raw.contains('\\') || raw.contains(':') {
        return Err(invalid("absolute or unsupported archive dependency"));
    }
    let mut bytes = Vec::new();
    let raw = raw.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            if i + 2 >= raw.len() {
                return Err(invalid("invalid URI escape"));
            }
            let hex = std::str::from_utf8(&raw[i + 1..i + 3])
                .map_err(|_| invalid("invalid URI escape"))?;
            bytes.push(u8::from_str_radix(hex, 16).map_err(|_| invalid("invalid URI escape"))?);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(bytes).map_err(|_| invalid("dependency path must be UTF-8"))?;
    if decoded.starts_with('/') || decoded.contains(['\\', ':']) {
        return Err(invalid("unsafe dependency path"));
    }
    let mut segments = note.split('/').collect::<Vec<_>>();
    segments.pop();
    for segment in decoded.split('/') {
        match segment {
            "." | "" => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(invalid("dependency escapes archive root"));
                }
            }
            v => segments.push(v),
        }
    }
    let path = segments.join("/");
    safe_entry(&path)?;
    Ok(Some(path))
}
/// Split before decoding: %23/%3F are resource bytes, not URI separators.
fn destination_parts(dest: &str) -> (&str, &str) {
    let split = dest.find(['?', '#']).unwrap_or(dest.len());
    dest.split_at(split)
}
fn asset_destination(path: &str, original: &str) -> String {
    format!("{}{}", uri(path), destination_parts(original).1)
}
pub fn uri(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub name: String,
    pub media_type: String,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveNote {
    pub path: String,
    pub note: blinko_core::domain::operations::PortableNote,
    pub links: BTreeMap<String, String>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub notes: Vec<ArchiveNote>,
    pub assets: Vec<Asset>,
}
#[derive(Clone, Debug)]
pub struct Parsed {
    pub batch: blinko_core::domain::operations::PortableBatch,
    pub manifest: Manifest,
    pub files: BTreeMap<String, Vec<u8>>,
}
pub fn canonical(
    note: &blinko_core::domain::operations::PortableNote,
    links: &BTreeMap<String, String>,
    assets: &[Asset],
) -> AppResult<String> {
    let mut n = note.note.clone();
    let mut replacements = BTreeMap::new();
    for (dest, path) in links {
        let asset = assets
            .iter()
            .find(|a| &a.path == path)
            .ok_or_else(|| invalid("missing attachment manifest"))?;
        replacements.insert(
            dest.clone(),
            format!("blinko-asset:{}{}", asset.sha256, destination_parts(dest).1),
        );
    }
    n.content = markdown::rewrite(&n.content, &replacements)?;
    Ok(transfer::normalized(
        note.source_namespace.clone(),
        note.source_id.clone(),
        note.created_at.clone(),
        note.updated_at.clone(),
        n,
    )?
    .source_digest)
}
pub async fn parse(pool: &PgPool, bytes: &[u8], limit: u64) -> AppResult<Parsed> {
    let files = inventory(bytes, limit)?;
    if files
        .keys()
        .filter(|p| p.to_ascii_lowercase().ends_with(".md"))
        .count()
        > 1000
    {
        return Err(invalid("ZIP exceeds 1000 Markdown notes"));
    }
    let mut warnings = Vec::new();
    let mut manifest: Manifest = if let Some(raw) = files.get("manifest.json") {
        let m: Manifest =
            serde_json::from_slice(raw).map_err(|_| invalid("invalid portable manifest"))?;
        if m.format != "blinko-markdown-v1" || m.version != 1 {
            return Err(invalid("unsupported portable manifest version"));
        }
        m
    } else {
        warnings.push(
            "External ZIP: unannotated notes use import time and normalized content identity."
                .into(),
        );
        let mut notes = Vec::new();
        let mut assets = BTreeMap::new();
        for (path, data) in files
            .iter()
            .filter(|(p, _)| p.to_ascii_lowercase().ends_with(".md"))
        {
            let batch = markdown::parse(pool, data).await?;
            warnings.extend(
                batch
                    .warnings
                    .into_iter()
                    .filter(|w| !w.starts_with("Unbundled")),
            );
            let note = batch.notes.into_iter().next().expect("one Markdown note");
            let mut links = BTreeMap::new();
            markdown::reject_html_resources(&note.note.content)?;
            for (_, dest) in markdown::links(&note.note.content)? {
                if let Some(asset_path) = resolve(path, &dest)? {
                    let data = files
                        .get(&asset_path)
                        .ok_or_else(|| invalid("missing package dependency"))?;
                    if asset_path.to_ascii_lowercase().ends_with(".md") {
                        return Err(invalid(
                            "cross-note links are unsupported package dependencies",
                        ));
                    }
                    assets.entry(asset_path.clone()).or_insert_with(|| Asset {
                        path: asset_path.clone(),
                        size: data.len() as u64,
                        sha256: hex::encode(Sha256::digest(data)),
                        name: asset_path.rsplit('/').next().unwrap_or(&asset_path).into(),
                        media_type: "application/octet-stream".into(),
                    });
                    links.insert(dest, asset_path);
                } else if !dest.starts_with('#') {
                    warnings.push(format!("External dependency (not fetched): {dest}"));
                }
            }
            notes.push(ArchiveNote {
                path: path.clone(),
                note,
                links,
            });
        }
        Manifest {
            format: "blinko-markdown-v1".into(),
            version: 1,
            notes,
            assets: assets.into_values().collect(),
        }
    };
    if manifest.notes.is_empty() || manifest.notes.len() > 1000 {
        return Err(invalid("ZIP requires 1..1000 notes"));
    }
    let mut paths = std::collections::BTreeSet::new();
    for asset in &manifest.assets {
        safe_entry(&asset.path)?;
        if !paths.insert(asset.path.clone()) || asset.path == "manifest.json" || asset.size > limit
        {
            return Err(invalid(
                "invalid duplicate or oversized attachment manifest",
            ));
        }
        let data = files
            .get(&asset.path)
            .ok_or_else(|| invalid("missing manifest attachment"))?;
        if data.len() as u64 != asset.size || hex::encode(Sha256::digest(data)) != asset.sha256 {
            return Err(invalid("attachment SHA256 or size mismatch"));
        }
    }
    for n in &mut manifest.notes {
        markdown::reject_html_resources(&n.note.note.content)?;
        safe_entry(&n.path)?;
        if !paths.insert(n.path.clone()) {
            return Err(invalid("duplicate manifest path"));
        }
        let data = files
            .get(&n.path)
            .ok_or_else(|| invalid("missing manifest note"))?;
        if files.contains_key("manifest.json") {
            let local = markdown::links(&n.note.note.content)?
                .into_iter()
                .filter_map(|(_, d)| {
                    if d.starts_with('#')
                        || d.starts_with("https://")
                        || d.starts_with("http://")
                        || d.starts_with("mailto:")
                    {
                        None
                    } else {
                        Some(d)
                    }
                })
                .collect::<std::collections::BTreeSet<_>>();
            if local != n.links.keys().cloned().collect() {
                return Err(invalid(
                    "manifest attachment links do not match note dependencies",
                ));
            }

            let parsed = markdown::parse(pool, data).await?;
            let expected = markdown::rewrite(
                &n.note.note.content,
                &n.links
                    .iter()
                    .map(|(dest, path)| {
                        (
                            dest.clone(),
                            format!("../{}", asset_destination(path, dest)),
                        )
                    })
                    .collect(),
            )?;
            let actual = &parsed.notes[0];
            if actual.note.content != expected
                || actual.source_id != n.note.source_id
                || actual.source_namespace != n.note.source_namespace
                || actual.created_at != n.note.created_at
                || actual.updated_at != n.note.updated_at
                || actual.note.note_type != n.note.note.note_type
                || actual.note.metadata != n.note.note.metadata
                || actual.note.is_archived != n.note.note.is_archived
                || actual.note.is_recycle != n.note.note.is_recycle
                || actual.note.is_top != n.note.note.is_top
                || actual.note.is_reviewed != n.note.note.is_reviewed
                || actual.note.sort_order != n.note.note.sort_order
            {
                return Err(invalid("Markdown does not match portable manifest"));
            }
            for value in [&n.note.created_at, &n.note.updated_at] {
                if value.is_none() {
                    return Err(invalid("native manifest requires original timestamps"));
                }
            }
        }
        n.note.source_digest = canonical(&n.note, &n.links, &manifest.assets)?;
    }
    let notes = manifest
        .notes
        .iter()
        .map(|n| n.note.clone())
        .collect::<Vec<_>>();
    transfer::validate_batch(&notes)?;
    warnings.truncate(24);
    Ok(Parsed {
        batch: blinko_core::domain::operations::PortableBatch { notes, warnings },
        manifest,
        files,
    })
}
pub fn pack(manifest: &Manifest, files: &BTreeMap<String, Vec<u8>>) -> AppResult<Vec<u8>> {
    use std::io::Write;
    if files.len() >= MAX_ENTRIES {
        return Err(invalid(
            "ZIP output exceeds 5000 entries including manifest",
        ));
    }
    transfer::measure_json(manifest, MAX_MANIFEST as usize)
        .map_err(|_| invalid("ZIP manifest exceeds 16 MiB"))?;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o600);
    let manifest_bytes =
        serde_json::to_vec(manifest).map_err(|_| invalid("cannot serialize manifest"))?;
    let mut total = manifest_bytes.len() as u64;
    for (name, data) in std::iter::once(("manifest.json", manifest_bytes.as_slice())).chain(
        files
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice())),
    ) {
        safe_entry(name)?;
        if name != "manifest.json" {
            total += data.len() as u64;
        }
        if total > MAX_EXPANDED {
            return Err(invalid("ZIP expanded output exceeds 256 MiB"));
        }
        zip.start_file(name, options)
            .map_err(|_| invalid("cannot write ZIP"))?;
        zip.write_all(data)
            .map_err(|_| invalid("cannot write ZIP"))?;
        if total + (files.len() as u64 + 1) * 1024 > MAX_COMPRESSED as u64 {
            return Err(invalid("ZIP compressed output exceeds 128 MiB"));
        }
    }
    let bytes = zip
        .finish()
        .map_err(|_| invalid("cannot finalize ZIP"))?
        .into_inner();
    if bytes.len() > MAX_COMPRESSED {
        return Err(invalid("ZIP compressed output exceeds 128 MiB"));
    }
    Ok(bytes)
}
impl Repository {
    pub async fn preflight_format(
        &self,
        owner: i64,
        format: &str,
        bytes: &[u8],
    ) -> AppResult<blinko_contract::operations::ImportPreviewResponse> {
        match format {
            "json" => self.preflight_json(owner, bytes).await,
            "markdown" => {
                let batch = markdown::parse(&self.pool, bytes).await?;
                self.preflight_batch(owner, &batch).await
            }
            "zip" => {
                let parsed = parse(&self.pool, bytes, object_limit()).await?;
                self.prepare().await?;
                let name = format!("source-{}.zip", Uuid::new_v4());
                let path = self.root.join(&name);
                write_private(&path, bytes).await?;
                let result=async {
                    let preview=self.preflight_batch(owner,&parsed.batch).await?;
                    sqlx::query("UPDATE portable_transfer_previews SET input=input||$2 WHERE id=$1 AND owner_id=$3")
                        .bind(Uuid::parse_str(&preview.preview_id).expect("UUID"))
                        .bind(json!({"archive":{"name":name,"sha256":hex::encode(Sha256::digest(bytes)),"size":bytes.len()}}))
                        .bind(owner as i32).execute(&self.pool).await.map_err(db)?;
                    Ok(preview)
                }.await;
                if result.is_err() {
                    let _ = tokio::fs::remove_file(path).await;
                }
                result
            }
            _ => Err(invalid("unsupported transfer format")),
        }
    }
    pub(super) async fn staged_archive(
        &self,
        input: &Value,
        limit: u64,
    ) -> AppResult<Option<Parsed>> {
        let Some(source) = input.get("archive") else {
            return Ok(None);
        };
        let name = source["name"]
            .as_str()
            .ok_or_else(|| invalid("invalid staged ZIP"))?;
        if !name.starts_with("source-") || !name.ends_with(".zip") || name.contains(['/', '\\']) {
            return Err(invalid("invalid staged ZIP path"));
        }
        let path = self.root.join(name);
        let meta = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(|_| invalid("staged ZIP unavailable"))?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_COMPRESSED as u64 {
            return Err(invalid("invalid staged ZIP file"));
        }
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|_| invalid("staged ZIP unavailable"))?;
        if source["size"].as_u64() != Some(bytes.len() as u64)
            || source["sha256"].as_str() != Some(&hex::encode(Sha256::digest(&bytes)))
        {
            return Err(invalid("staged ZIP hash mismatch"));
        }
        Ok(Some(parse(&self.pool, &bytes, limit).await?))
    }
}
fn object_limit() -> u64 {
    std::env::var("BLINKO_STORAGE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100 * 1024 * 1024)
}
impl Handler {
    pub(super) async fn transfer_storage(
        &self,
    ) -> AppResult<Arc<dyn blinko_core::ports::storage::ObjectStorage>> {
        use blinko_core::ports::storage::ObjectStorage;
        let root = self
            .backup
            .as_ref()
            .ok_or_else(|| invalid("storage root unavailable"))?
            .storage_root
            .to_string_lossy()
            .into_owned();
        let live =
            crate::storage::LiveStorage::new(self.repository.pool.clone(), root, object_limit())
                .await?;
        live.snapshot()
            .await?
            .ok_or_else(|| invalid("storage snapshot unavailable"))
    }
    /// Reservations are independently durable. The upload itself runs under the
    /// note transaction's job/operation locks, so terminal cleanup cannot race it.
    pub(super) async fn reserve_assets(
        &self,
        job: &ClaimedJob,
        id: Uuid,
        owner: i32,
        parsed: &Parsed,
        storage: &dyn blinko_core::ports::storage::ObjectStorage,
    ) -> AppResult<()> {
        use blinko_core::ports::storage::StorageKey;
        for (index, note) in parsed.manifest.notes.iter().enumerate() {
            let mut tx = self.repository.fence(job, id).await?;
            let prior:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM portable_note_sources WHERE owner_id=$1 AND source_namespace=$2 AND source_id=$3)").bind(owner).bind(&note.note.source_namespace).bind(&note.note.source_id).fetch_one(&mut *tx).await.map_err(db)?;
            if prior {
                continue;
            }
            for path in note
                .links
                .values()
                .collect::<std::collections::BTreeSet<_>>()
            {
                let existing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM portable_attachment_intents WHERE operation_id=$1 AND source_index=$2 AND archive_path=$3)").bind(id).bind(index as i32).bind(path).fetch_one(&mut *tx).await.map_err(db)?;
                if existing {
                    continue;
                }
                let asset = parsed
                    .manifest
                    .assets
                    .iter()
                    .find(|a| &a.path == path)
                    .ok_or_else(|| invalid("asset missing"))?;
                let key = StorageKey::parse(format!("portable/{owner}/{id}/{}", Uuid::new_v4()))?;
                let target = storage.upload_path(&key)?;
                let attachment:i32=sqlx::query_scalar("INSERT INTO attachments(name,path,size,type,\"accountId\",\"storageState\") VALUES($1,$2,$3::text::numeric,$4,$5,'pending') RETURNING id").bind(&asset.name).bind(&target).bind(asset.size.to_string()).bind(&asset.media_type).bind(owner).fetch_one(&mut *tx).await.map_err(db)?;
                sqlx::query("INSERT INTO portable_attachment_intents(operation_id,source_index,archive_path,attachment_id) VALUES($1,$2,$3,$4)").bind(id).bind(index as i32).bind(path).bind(attachment).execute(&mut *tx).await.map_err(db)?;
            }
            assert_live_lease(&mut tx, job).await?;
            tx.commit().await.map_err(db)?;
        }
        Ok(())
    }
    pub(super) async fn import_assets(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        index: usize,
        owner: i32,
        parsed: &Parsed,
        storage: &dyn blinko_core::ports::storage::ObjectStorage,
    ) -> AppResult<(String, Vec<i32>)> {
        use blinko_core::ports::storage::StoragePutOptions;
        let note = &parsed.manifest.notes[index];
        let mut replacements = BTreeMap::new();
        let mut ids = Vec::new();
        let mut uploads = BTreeMap::new();
        for (dest, path) in &note.links {
            let (attachment,target,state):(i32,String,String)=sqlx::query_as("SELECT a.id,a.path,a.\"storageState\" FROM portable_attachment_intents p JOIN attachments a ON a.id=p.attachment_id WHERE p.operation_id=$1 AND p.source_index=$2 AND p.archive_path=$3 AND a.\"accountId\"=$4 FOR UPDATE OF a").bind(id).bind(index as i32).bind(path).bind(owner).fetch_one(&mut **tx).await.map_err(db)?;
            if !["pending", "ready"].contains(&state.as_str()) {
                return Err(invalid("attachment intent unavailable"));
            }
            // Reserve/lock all catalog destinations, then bound and domain-validate
            // the actual persisted representation before any object I/O.
            replacements.insert(
                dest.clone(),
                asset_destination(&format!("/api/v2/resources/{attachment}/content"), dest),
            );
            uploads.insert(path.clone(), target);
            ids.push(attachment);
        }
        let mut target_note = note.note.clone();
        target_note.note.content = markdown::rewrite_bounded(
            &note.note.note.content,
            &replacements,
            blinko_core::domain::operations::MAX_NOTE_CONTENT_BYTES,
        )?;
        transfer::validate_batch(std::slice::from_ref(&target_note))?;
        for (path, target) in uploads {
            let asset = parsed
                .manifest
                .assets
                .iter()
                .find(|a| a.path == path)
                .ok_or_else(|| invalid("asset missing"))?;
            let key = storage.key_for_path(&target)?;
            if storage.exists(&key).await? {
                let bytes = read_object(storage, &target, asset.size).await?;
                if hex::encode(Sha256::digest(&bytes)) != asset.sha256 {
                    return Err(invalid("existing intent object checksum mismatch"));
                }
            } else {
                let data = bytes::Bytes::from(parsed.files[&path].clone());
                storage
                    .put(
                        &key,
                        Box::pin(futures_util::stream::once(async move { Ok(data) })),
                        StoragePutOptions {
                            expected_size: Some(asset.size),
                        },
                    )
                    .await?;
                let bytes = read_object(storage, &target, asset.size).await?;
                if hex::encode(Sha256::digest(&bytes)) != asset.sha256 {
                    return Err(invalid("uploaded attachment checksum mismatch"));
                }
            }
        }
        Ok((target_note.note.content, ids))
    }
}
pub(super) async fn read_object(
    storage: &dyn blinko_core::ports::storage::ObjectStorage,
    path: &str,
    size: u64,
) -> AppResult<Vec<u8>> {
    use futures_util::StreamExt;
    if size > storage.max_object_bytes().unwrap_or(MAX_EXPANDED) {
        return Err(invalid("attachment exceeds object limit"));
    }
    let key = storage.key_for_path(path)?;
    let mut object = storage.get(&key).await?;
    if object.metadata.size != size {
        return Err(invalid("attachment size changed"));
    }
    let mut data = Vec::with_capacity(size as usize);
    while let Some(chunk) = object.body.next().await {
        let chunk = chunk?;
        if data.len() as u64 + chunk.len() as u64 > size {
            return Err(invalid("attachment stream exceeds size"));
        }
        data.extend_from_slice(&chunk);
    }
    if data.len() as u64 != size {
        return Err(invalid("incomplete attachment bytes"));
    }
    Ok(data)
}

pub(super) async fn export_bytes(
    tx: &mut Transaction<'_, Postgres>,
    owner: i32,
    rows: &[(i32, Value)],
    storage: &dyn blinko_core::ports::storage::ObjectStorage,
) -> AppResult<(Vec<u8>, Vec<((String, String), String)>)> {
    let mut manifest = Manifest {
        format: "blinko-markdown-v1".into(),
        version: 1,
        notes: vec![],
        assets: vec![],
    };
    let mut files = BTreeMap::new();
    let mut resources = BTreeMap::<String, (i32, String)>::new();
    for (_, value) in rows {
        let mut dto = value.clone();
        for key in ["source_id", "source_namespace", "created_at", "updated_at"] {
            dto.as_object_mut().expect("export object").remove(key);
        }
        let mut note = transfer::normalized(
            value["source_namespace"]
                .as_str()
                .ok_or_else(|| invalid("source namespace unavailable"))?
                .into(),
            value["source_id"]
                .as_str()
                .ok_or_else(|| invalid("source ID unavailable"))?
                .into(),
            value["created_at"].as_str().map(str::to_owned),
            value["updated_at"].as_str().map(str::to_owned),
            from_dto(serde_json::from_value(dto).map_err(|_| invalid("invalid export note"))?),
        )?;
        markdown::reject_html_resources(&note.note.content)?;
        let path = format!("notes/{:04}.md", manifest.notes.len() + 1);
        let mut links = BTreeMap::new();
        let mut literal_destinations = BTreeMap::new();
        for (_, dest) in markdown::links(&note.note.content)? {
            if dest.starts_with("http://")
                || dest.starts_with("https://")
                || dest.starts_with("mailto:")
                || dest.starts_with('#')
            {
                continue;
            }
            if !dest.starts_with("/api/") {
                return Err(invalid(
                    "missing or unsupported local export resource; use ZIP with readable catalog attachments",
                ));
            }
            // Persisted destinations may be exact keys containing literal URI
            // separators/escapes. Never truncate or decode an existing identity,
            // including foreign, nonready or ambiguous historical identities.
            let exact: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE path=$1) OR EXISTS(SELECT 1 FROM file_operations WHERE (state='completed' AND source_path=$1) OR (state='pending' AND $1 IN (source_path,target_path)))")
                .bind(&dest).fetch_one(&mut **tx).await.map_err(db)?;
            let (candidates, portable_dest) = if exact {
                (vec![dest.clone()], uri(&dest))
            } else {
                let (resource, _) = destination_parts(&dest);
                (
                    vec![resource.to_owned(), decode_catalog(resource)?],
                    dest.clone(),
                )
            };
            let matches:Vec<(i32,String,String,String,String)>=sqlx::query_as("SELECT id,path,name,type,size::text FROM attachments WHERE \"accountId\"=$1 AND (('/api/v2/resources/' || id::text || '/content')=ANY($2) OR path=ANY($2) OR EXISTS(SELECT 1 FROM file_operations f WHERE f.attachment_id=attachments.id AND f.source_path=ANY($2) AND f.state='completed' AND NOT EXISTS(SELECT 1 FROM attachments current WHERE current.path=f.source_path) AND NOT EXISTS(SELECT 1 FROM file_operations conflict WHERE conflict.source_path=f.source_path AND conflict.state='completed' AND conflict.attachment_id<>attachments.id))) AND \"storageState\"='ready' AND name<>'.folder' AND NOT EXISTS(SELECT 1 FROM file_operations WHERE attachment_id=attachments.id AND state='pending') ORDER BY id LIMIT 2").bind(owner).bind(candidates).fetch_all(&mut **tx).await.map_err(db)?;
            if matches.len() != 1 {
                return Err(invalid(
                    "export attachment missing, foreign, pending or ambiguous",
                ));
            }
            let (attachment, catalog, name, media_type, size) =
                matches.into_iter().next().expect("one resource");
            let size: u64 = size.parse().map_err(|_| invalid("invalid resource size"))?;
            let data = read_object(storage, &catalog, size).await?;
            let sha256 = hex::encode(Sha256::digest(&data));
            // Equal byte content may have different original names/media types.
            // Deduplicate only the complete portable asset representation.
            let identity = serde_json::to_vec(&(&sha256, &name, &media_type))
                .map_err(|_| invalid("invalid asset identity"))?;
            let asset_path = format!("assets/{}", hex::encode(Sha256::digest(identity)));
            if !files.contains_key(&asset_path) {
                manifest.assets.push(Asset {
                    path: asset_path.clone(),
                    size,
                    sha256: sha256.clone(),
                    name,
                    media_type,
                });
                files.insert(asset_path.clone(), data);
            }
            resources.insert(catalog.clone(), (attachment, sha256));
            if exact {
                // v1 portable destinations are URIs. Encode the full literal key
                // only in this exported AST so import does not reinterpret a
                // key's #/? tail as a query/fragment on the replacement object.
                literal_destinations.insert(dest, portable_dest.clone());
            }
            links.insert(portable_dest, asset_path);
        }
        note.note.content = markdown::rewrite(&note.note.content, &literal_destinations)?;
        let replacements = links
            .iter()
            .map(|(dest, path)| {
                (
                    dest.clone(),
                    format!("../{}", asset_destination(path, dest)),
                )
            })
            .collect();
        let body = markdown::rewrite(&note.note.content, &replacements)?;
        files.insert(path.clone(), markdown::render(value, &body)?);
        note.source_digest = canonical(&note, &links, &manifest.assets)?;
        manifest.notes.push(ArchiveNote { path, note, links });
        if files.values().map(Vec::len).sum::<usize>() > MAX_COMPRESSED {
            return Err(invalid("ZIP exceeds 128 MiB output limit"));
        }
    }
    // In REPEATABLE READ, locking a row changed since the snapshot raises a
    // serialization error. Locks persist through fenced artifact publication.
    let note_ids = rows.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    sqlx::query("SELECT id FROM notes WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(note_ids)
        .execute(&mut **tx)
        .await
        .map_err(|_| invalid("notes changed during export; retry"))?;
    let attachment_ids = resources.values().map(|(id, _)| *id).collect::<Vec<_>>();
    sqlx::query("SELECT id FROM attachments WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(attachment_ids)
        .execute(&mut **tx)
        .await
        .map_err(|_| invalid("resources changed during export; retry"))?;
    for (catalog, (_, sha)) in &resources {
        let asset = manifest
            .assets
            .iter()
            .find(|a| &a.sha256 == sha)
            .expect("asset checked");
        let data = read_object(storage, catalog, asset.size).await?;
        if hex::encode(Sha256::digest(data)) != *sha {
            return Err(invalid("resource bytes changed during export; retry"));
        }
    }
    let digests = manifest
        .notes
        .iter()
        .map(|n| {
            (
                (n.note.source_namespace.clone(), n.note.source_id.clone()),
                n.note.source_digest.clone(),
            )
        })
        .collect();
    Ok((pack(&manifest, &files)?, digests))
}
fn decode_catalog(dest: &str) -> AppResult<String> {
    // No form decoding: '+' is a literal path byte.
    let mut out = Vec::new();
    let raw = dest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| invalid("invalid catalog URI UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in entries {
            z.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap().into_inner()
    }
    #[test]
    fn portable_archive_safe_inventory_and_limits() {
        let bytes = zip(&[("notes/a.md", b"hello"), ("assets/图片%#.png", b"bytes")]);
        let items = inventory(&bytes, 32).unwrap();
        assert_eq!(items["assets/图片%#.png"], b"bytes");
        for name in ["../x", "/x", "C:/x", "folder/../x", r"folder\x"] {
            assert!(inventory(&zip(&[(name, b"hi")]), 32).is_err(), "{name}");
        }
        assert!(inventory(&bytes, 4).is_err());
        let mut damaged = bytes;
        damaged[40] ^= 1;
        assert!(inventory(&damaged, 32).is_err());
    }
    #[test]
    fn portable_archive_rejects_duplicate_central_names_and_bombs() {
        let mut bytes = zip(&[("a.md", b"first"), ("b.md", b"second")]);
        for i in 0..bytes.len() - 4 {
            if &bytes[i..i + 4] == b"b.md" {
                bytes[i..i + 4].copy_from_slice(b"a.md");
            }
        }
        assert!(
            inventory(&bytes, 32).is_err(),
            "duplicate central entries must be rejected before ZipArchive hides them"
        );
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        z.start_file(
            "bomb.md",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        z.write_all(&vec![b'x'; 100_000]).unwrap();
        let bomb = z.finish().unwrap().into_inner();
        assert!(inventory(&bomb, 100_000).is_err());
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        z.add_symlink(
            "link",
            "elsewhere",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        let symlink = z.finish().unwrap().into_inner();
        assert!(inventory(&symlink, 100).is_err());
        let entries = (0..5001)
            .map(|i| (format!("{i}.md"), b"x".as_slice()))
            .collect::<Vec<_>>();
        let borrowed = entries
            .iter()
            .map(|(n, b)| (n.as_str(), *b))
            .collect::<Vec<_>>();
        assert!(inventory(&zip(&borrowed), 100).is_err());
        let mut encrypted = zip(&[("a.md", b"first")]);
        for i in 0..encrypted.len() - 10 {
            if &encrypted[i..i + 4] == b"PK\x03\x04" {
                encrypted[i + 6] |= 1;
            }
            if &encrypted[i..i + 4] == b"PK\x01\x02" {
                encrypted[i + 8] |= 1;
            }
        }
        assert!(inventory(&encrypted, 100).is_err());
    }
    #[test]
    fn portable_archive_public_byte_limits_are_checked_before_extraction() {
        assert!(inventory(&vec![0; MAX_COMPRESSED + 1], u64::MAX).is_err());
        assert!(markdown::split_front_matter(&vec![b'x'; markdown::MAX_MARKDOWN + 1]).is_err());
        let mut bytes = zip(&[("one.bin", b"a"), ("two.bin", b"b"), ("three.bin", b"c")]);
        for i in 0..bytes.len() - 46 {
            if &bytes[i..i + 4] == b"PK\x01\x02" {
                bytes[i + 20..i + 24].copy_from_slice(&2_000_000u32.to_le_bytes());
                bytes[i + 24..i + 28].copy_from_slice(&100_000_000u32.to_le_bytes());
            }
        }
        assert!(
            inventory(&bytes, 100_000_000).is_err(),
            "300 MB expansion is rejected without allocating/decompressing content"
        );
    }
    #[test]
    fn portable_archive_output_enforces_its_manifest_and_entry_limits() {
        let empty = Manifest {
            format: "blinko-markdown-v1".into(),
            version: 1,
            notes: vec![],
            assets: vec![],
        };
        let files = (0..5000)
            .map(|i| (format!("assets/{i}"), vec![b'x']))
            .collect();
        assert!(
            pack(&empty, &files).is_err(),
            "manifest plus 5000 files exceeds 5000 entries"
        );
        let note = transfer::normalized(
            "output".into(),
            "one".into(),
            None,
            None,
            TransferNote {
                content: "x".repeat(17 * 1024 * 1024),
                note_type: 1,
                is_archived: false,
                is_recycle: false,
                is_top: false,
                is_reviewed: false,
                metadata: None,
                sort_order: 0,
            },
        )
        .unwrap();
        let manifest = Manifest {
            notes: vec![ArchiveNote {
                path: "notes/one.md".into(),
                note,
                links: BTreeMap::new(),
            }],
            ..empty
        };
        assert!(
            pack(&manifest, &BTreeMap::new()).is_err(),
            "manifest output must obey the reader's 16 MiB bound"
        );
    }
    #[test]
    fn portable_archive_relative_links_decode_once() {
        assert_eq!(
            resolve("notes/a.md", "../assets/图片%25%23.png").unwrap(),
            Some("assets/图片%#.png".into())
        );
        assert_eq!(
            resolve("notes/a.md", "../assets/literal%2525.png").unwrap(),
            Some("assets/literal%25.png".into())
        );
        assert!(resolve("notes/a.md", "../../escape.png").is_err());
        assert_eq!(
            resolve("a.md", "https://example.test/image.png").unwrap(),
            None
        );
        assert!(resolve("a.md", "C:/x").is_err());
    }
}
