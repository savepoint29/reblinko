use std::{collections::BTreeMap, sync::Arc};

use uuid::Uuid;

use crate::{
    AppError, AppResult,
    domain::attachment::{
        Attachment, AttachmentBrowserItem, AttachmentBrowserQuery, AttachmentLocationUpdate,
        AttachmentUpload, NewAttachment,
    },
    ports::{
        attachments::AttachmentRepository,
        storage::{
            ObjectStorage, StorageKey, StorageLocation, StoragePutOptions, StorageRange,
            StorageStream, StoredObject,
        },
    },
};

#[derive(Clone)]
pub struct AttachmentService {
    repository: Arc<dyn AttachmentRepository>,
    storage: Arc<dyn ObjectStorage>,
}

impl AttachmentService {
    #[must_use]
    pub fn new(repository: Arc<dyn AttachmentRepository>, storage: Arc<dyn ObjectStorage>) -> Self {
        Self {
            repository,
            storage,
        }
    }

    /// Composition access to the same storage adapter used by attachment operations.
    #[must_use]
    pub fn object_storage(&self) -> Arc<dyn ObjectStorage> {
        self.storage.clone()
    }

    async fn operation_storage(&self) -> AppResult<Arc<dyn ObjectStorage>> {
        Ok(self
            .storage
            .snapshot()
            .await?
            .unwrap_or_else(|| self.storage.clone()))
    }

    #[must_use]
    pub fn max_upload_bytes(&self) -> Option<u64> {
        self.storage.max_object_bytes()
    }

    pub async fn storage_health(&self) -> AppResult<()> {
        self.storage.health().await
    }

    pub async fn upload(
        &self,
        account_id: i64,
        request: &AttachmentUpload,
        body: StorageStream,
    ) -> AppResult<Attachment> {
        let storage = self.operation_storage().await?;
        let safe_name = sanitize_upload_name(&request.name);
        let key = StorageKey::parse(format!("uploads/{}-{safe_name}", Uuid::new_v4().simple()))?;
        let path = storage.upload_path(&key)?;
        let upload_key = storage.key_for_path(&path)?;
        let location = StorageLocation::parse(&path)?;
        let prefix_path = location
            .key()
            .as_str()
            .rsplit_once('/')
            .map_or(String::new(), |(prefix, _)| prefix.replace('/', ","));
        let depth = i32::try_from(location.key().segments().count().saturating_sub(1))
            .map_err(|_| AppError::InvalidInput("attachment path depth overflow".to_owned()))?;
        let input = NewAttachment {
            name: safe_name,
            path,
            size: request.expected_size.unwrap_or(0),
            attachment_type: request.attachment_type.clone(),
            note_id: request.note_id,
            prefix_path,
            depth: Some(depth),
            metadata: request.metadata.clone(),
        };
        let attachment_id = self
            .repository
            .create_pending_owned(account_id, &input)
            .await?
            .ok_or_else(|| AppError::NotFound("note not found".to_owned()))?;

        let stored = match storage
            .put(
                &upload_key,
                body,
                StoragePutOptions {
                    expected_size: request.expected_size,
                },
            )
            .await
        {
            Ok(stored) => stored,
            Err(error) => {
                let _ = self
                    .repository
                    .mark_failed_and_enqueue_cleanup(
                        account_id,
                        attachment_id,
                        &format!("upload failed: {error}"),
                    )
                    .await;
                return Err(error);
            }
        };

        match self
            .repository
            .mark_ready_owned(account_id, attachment_id, stored.size)
            .await
        {
            Ok(Some(attachment)) => Ok(attachment),
            Ok(None) => {
                let _ = storage.delete(&upload_key).await;
                let _ = self
                    .repository
                    .mark_failed_and_enqueue_cleanup(
                        account_id,
                        attachment_id,
                        "attachment disappeared before ready transition",
                    )
                    .await;
                Err(AppError::NotFound("attachment not found".to_owned()))
            }
            Err(error) => {
                let delete_result = storage.delete(&upload_key).await;
                let reason = match delete_result {
                    Ok(_) => format!("ready transition failed after object compensation: {error}"),
                    Err(delete_error) => format!(
                        "ready transition failed and object compensation failed: {error}; {delete_error}"
                    ),
                };
                let _ = self
                    .repository
                    .mark_failed_and_enqueue_cleanup(account_id, attachment_id, &reason)
                    .await;
                Err(error)
            }
        }
    }

    pub async fn readable_metadata_by_path(
        &self,
        account_id: i64,
        path: &str,
    ) -> AppResult<Attachment> {
        self.repository
            .find_readable_by_path(account_id, path)
            .await?
            .ok_or_else(|| AppError::NotFound("attachment not found".into()))
    }

    pub async fn metadata(&self, account_id: i64, attachment_id: i64) -> AppResult<Attachment> {
        self.repository
            .find_owned(account_id, attachment_id)
            .await?
            .ok_or_else(|| AppError::NotFound("attachment not found".to_owned()))
    }

    pub async fn content(
        &self,
        account_id: i64,
        attachment_id: i64,
    ) -> AppResult<(Attachment, StoredObject)> {
        self.content_range(account_id, attachment_id, None).await
    }

    pub async fn readable_metadata(
        &self,
        account_id: i64,
        attachment_id: i64,
    ) -> AppResult<Attachment> {
        self.repository
            .find_readable(account_id, attachment_id)
            .await?
            .ok_or_else(|| AppError::NotFound("attachment not found".into()))
    }

    pub async fn content_range(
        &self,
        account_id: i64,
        attachment_id: i64,
        range: Option<StorageRange>,
    ) -> AppResult<(Attachment, StoredObject)> {
        let storage = self.operation_storage().await?;
        let attachment = self.readable_metadata(account_id, attachment_id).await?;
        let key = storage.key_for_path(&attachment.path)?;
        let object = match range {
            Some(range) => storage.get_range(&key, range).await?,
            None => storage.get(&key).await?,
        };
        Ok((attachment, object))
    }

    pub async fn content_by_path(
        &self,
        account: i64,
        path: &str,
    ) -> AppResult<(Attachment, StoredObject)> {
        self.content_by_path_range(account, path, None).await
    }
    pub async fn content_by_path_range(
        &self,
        account: i64,
        path: &str,
        range: Option<StorageRange>,
    ) -> AppResult<(Attachment, StoredObject)> {
        let storage = self.operation_storage().await?;
        let a = self
            .repository
            .find_readable_by_path(account, path)
            .await?
            .ok_or_else(|| AppError::NotFound("attachment not found".into()))?;
        let key = storage.key_for_path(&a.path)?;
        let object = match range {
            Some(range) => storage.get_range(&key, range).await?,
            None => storage.get(&key).await?,
        };
        Ok((a, object))
    }
    pub async fn legacy_content(
        &self,
        api_path: &str,
        key: &StorageKey,
        account_id: Option<i64>,
        range: Option<StorageRange>,
    ) -> AppResult<(Option<Attachment>, StoredObject)> {
        let storage = self.operation_storage().await?;
        let access = self.repository.find_access_by_path(api_path).await?;
        if access.is_none() && self.repository.path_has_any_record(api_path).await? {
            return Err(AppError::NotFound("storage object not found".to_owned()));
        }
        match (&access, account_id) {
            (Some(access), None) if !access.note_is_share => {
                return Err(AppError::Unauthorized("Unauthorized".to_owned()));
            }
            (Some(access), Some(account_id))
                if !access.note_is_share
                    && access.attachment.account_id != Some(account_id)
                    && access.note_account_id != Some(account_id) =>
            {
                return Err(AppError::Forbidden(
                    "attachment belongs to another account".to_owned(),
                ));
            }
            (None, None) => {
                return Err(AppError::Unauthorized("Unauthorized".to_owned()));
            }
            _ => {}
        }

        let resolved = storage.key_for_path(
            access
                .as_ref()
                .map_or(api_path, |access| access.attachment.path.as_str()),
        )?;
        let _ = key; // HTTP capture is not a backend identity.
        let object = match range {
            Some(range) => storage.get_range(&resolved, range).await?,
            None => storage.get(&resolved).await?,
        };
        Ok((access.map(|access| access.attachment), object))
    }

    pub async fn raw_legacy_content(
        &self,
        key: &StorageKey,
        range: Option<StorageRange>,
    ) -> AppResult<StoredObject> {
        let storage = self.operation_storage().await?;
        let resolved = storage.key_for_path(&format!("/api/file/{key}"))?;
        match range {
            Some(range) => storage.get_range(&resolved, range).await,
            None => storage.get(&resolved).await,
        }
    }

    pub async fn list_for_note(&self, account_id: i64, note_id: i64) -> AppResult<Vec<Attachment>> {
        self.repository.list_for_note(account_id, note_id).await
    }

    pub async fn attach_paths(
        &self,
        account_id: i64,
        note_id: i64,
        paths: &[String],
    ) -> AppResult<Vec<Attachment>> {
        if paths.is_empty() {
            return self.list_for_note(account_id, note_id).await;
        }
        self.repository
            .attach_paths_to_note(account_id, note_id, paths)
            .await
    }

    pub async fn delete(&self, account_id: i64, attachment_id: i64) -> AppResult<()> {
        self.repository
            .request_delete_owned(account_id, attachment_id, "explicit attachment delete")
            .await?
            .ok_or_else(|| AppError::NotFound("attachment not found".to_owned()))?;
        Ok(())
    }

    pub async fn delete_by_path(&self, account_id: i64, path: &str) -> AppResult<()> {
        let attachment = self
            .repository
            .find_owned_by_path(account_id, path)
            .await?
            .ok_or_else(|| AppError::NotFound("File not found".to_owned()))?;
        self.delete(account_id, attachment.id).await
    }

    pub async fn create_folder(
        &self,
        account_id: i64,
        folder_name: &str,
        parent_folder: Option<&str>,
    ) -> AppResult<(String, String)> {
        let storage = self.operation_storage().await?;
        validate_browser_segment(folder_name)?;
        let parent = parent_folder.unwrap_or("").trim_matches('/');
        let key = if parent.is_empty() {
            format!("{folder_name}/.folder")
        } else {
            format!("{parent}/{folder_name}/.folder")
        };
        let storage_key = StorageKey::parse(key)?;
        let path = if parent.is_empty() {
            storage.upload_path(&storage_key)?
        } else {
            // Browser parents contain complete object keys, including an upload
            // prefix. Preserve their backend and do not apply that prefix twice.
            let mut parent_location: Option<StorageLocation> = None;
            for attachment in self.repository.list_browser_owned(account_id).await? {
                let Ok(location) = StorageLocation::parse(&attachment.path) else {
                    continue;
                };
                if location.key().as_str().starts_with(&format!("{parent}/")) {
                    if parent_location.as_ref().is_some_and(|existing| {
                        existing.with_key("identity").ok() != location.with_key("identity").ok()
                    }) {
                        return Err(AppError::InvalidInput(
                            "ambiguous folder storage profile".into(),
                        ));
                    }
                    parent_location = Some(location);
                }
            }
            let location = match parent_location {
                Some(location) => location,
                None => StorageLocation::parse(&storage.upload_path(&storage_key)?)?,
            };
            location.with_key(storage_key.as_str())?
        };
        let object_key = storage.key_for_path(&path)?;
        let location = StorageLocation::parse(&path)?;
        let prefix_path = location
            .key()
            .segments()
            .take(location.key().segments().count().saturating_sub(1))
            .collect::<Vec<_>>()
            .join(",");
        let folder_path = prefix_path.clone();
        let input = NewAttachment {
            name: ".folder".to_owned(),
            path,
            size: 0,
            attachment_type: "folder".to_owned(),
            note_id: None,
            prefix_path,
            depth: None,
            metadata: None,
        };
        let id = self
            .repository
            .create_pending_owned(account_id, &input)
            .await?
            .ok_or_else(|| AppError::Internal("failed to stage folder marker".to_owned()))?;
        // A failed/interrupted creation remains pending for the marker repair CLI.
        // Never enqueue deletion of a pre-existing colliding object.
        storage.ensure_empty_marker(&object_key).await?;
        self.repository
            .mark_ready_owned(account_id, id, 0)
            .await?
            .ok_or_else(|| AppError::Internal("failed to publish folder marker".to_owned()))?;
        Ok((folder_name.to_owned(), folder_path))
    }

    pub async fn browser_list(
        &self,
        account_id: i64,
        query: &AttachmentBrowserQuery,
    ) -> AppResult<Vec<AttachmentBrowserItem>> {
        let attachments = self.repository.list_browser_owned(account_id).await?;
        let mut items = if !query.search_text.is_empty() {
            let needle = query.search_text.to_lowercase();
            attachments
                .into_iter()
                .filter(|attachment| {
                    attachment.name.to_lowercase().contains(&needle)
                        || attachment.path.to_lowercase().contains(&needle)
                })
                .map(AttachmentBrowserItem::from)
                .collect::<Vec<_>>()
        } else {
            browser_items(attachments, query.folder.as_deref())
        };

        items.sort_by(|left, right| {
            right
                .is_folder
                .cmp(&left.is_folder)
                .then_with(|| left.sort_order.cmp(&right.sort_order))
                .then_with(|| right.updated_at_millis.cmp(&left.updated_at_millis))
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(items
            .into_iter()
            .skip(query.offset())
            .take(query.limit())
            .collect())
    }

    pub async fn rename_file(
        &self,
        account_id: i64,
        attachment_id: i64,
        new_name: &str,
    ) -> AppResult<Attachment> {
        let storage = self.operation_storage().await?;
        validate_browser_segment(new_name)?;
        let attachment = self.metadata(account_id, attachment_id).await?;
        let location = StorageLocation::parse(&attachment.path)?;
        let source = location.key();
        let parent = source.as_str().rsplit_once('/').map(|(parent, _)| parent);
        let target_text = parent.map_or_else(
            || new_name.to_owned(),
            |parent| format!("{parent}/{new_name}"),
        );
        let target = StorageKey::parse(target_text)?;
        let update = AttachmentLocationUpdate {
            name: new_name.to_owned(),
            path: StorageLocation::parse(&attachment.path)?.with_key(target.as_str())?,
            prefix_path: attachment.prefix_path.clone().unwrap_or_default(),
            depth: attachment.depth,
        };
        self.repository
            .relocate_owned(account_id, attachment_id, &update, storage.as_ref())
            .await?
            .ok_or_else(|| AppError::NotFound("attachment not found".to_owned()))
    }

    pub async fn rename_folder(
        &self,
        account_id: i64,
        old_prefix: &str,
        new_prefix: &str,
    ) -> AppResult<()> {
        let storage = self.operation_storage().await?;
        validate_prefix(new_prefix)?;
        let attachments = self
            .repository
            .list_prefix_owned(account_id, old_prefix)
            .await?;
        for attachment in attachments {
            let old_api = attachment.path.clone();
            let new_attachment_prefix = replace_prefix(
                attachment.prefix_path.as_deref().unwrap_or(""),
                old_prefix,
                new_prefix,
            );
            let old_folder = old_prefix.replace(',', "/");
            let new_folder = new_prefix.replace(',', "/");
            let location = StorageLocation::parse(&old_api)?;
            let relative = location
                .key()
                .as_str()
                .strip_prefix(&format!("{old_folder}/"))
                .ok_or_else(|| {
                    AppError::InvalidInput("folder resource path does not match its prefix".into())
                })?;
            let new_api = location.with_key(&format!("{new_folder}/{relative}"))?;
            let depth = if new_attachment_prefix.is_empty() {
                Some(0)
            } else {
                i32::try_from(new_attachment_prefix.split(',').count()).ok()
            };
            self.repository
                .relocate_owned(
                    account_id,
                    attachment.id,
                    &AttachmentLocationUpdate {
                        name: attachment.name,
                        path: new_api,
                        prefix_path: new_attachment_prefix,
                        depth,
                    },
                    storage.as_ref(),
                )
                .await?
                .ok_or_else(|| AppError::NotFound("attachment not found".to_owned()))?;
        }
        Ok(())
    }

    pub async fn move_files(
        &self,
        account_id: i64,
        attachment_ids: &[i64],
        target_folder: &str,
    ) -> AppResult<()> {
        let storage = self.operation_storage().await?;
        validate_prefix(target_folder)?;
        if attachment_ids.is_empty()
            || attachment_ids.len() > 100
            || attachment_ids.iter().any(|id| *id <= 0)
        {
            return Err(AppError::InvalidInput("select 1–100 resources".to_owned()));
        }
        let requested = attachment_ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        let attachments = self
            .repository
            .find_many_owned(account_id, attachment_ids)
            .await?;
        // Ownership lookup omits inaccessible/missing IDs. Reject an incomplete
        // selection before creating any per-file relocation journal or moving bytes.
        let found = attachments
            .iter()
            .map(|attachment| attachment.id)
            .collect::<std::collections::BTreeSet<_>>();
        if found != requested {
            return Err(AppError::NotFound("Attachments not found".to_owned()));
        }

        for attachment in attachments {
            let folder = target_folder.replace(',', "/");
            let target_text = if folder.is_empty() {
                attachment.name.clone()
            } else {
                format!("{folder}/{}", attachment.name)
            };
            let target = StorageKey::parse(target_text)?;
            let depth = if target_folder.is_empty() {
                Some(0)
            } else {
                i32::try_from(target_folder.split(',').count()).ok()
            };
            self.repository
                .relocate_owned(
                    account_id,
                    attachment.id,
                    &AttachmentLocationUpdate {
                        name: attachment.name.clone(),
                        path: StorageLocation::parse(&attachment.path)?
                            .with_key(target.as_str())?,
                        prefix_path: target_folder.to_owned(),
                        depth,
                    },
                    storage.as_ref(),
                )
                .await?
                .ok_or_else(|| AppError::NotFound("attachment not found".to_owned()))?;
        }
        Ok(())
    }

    pub async fn delete_folder(&self, account_id: i64, prefix: &str) -> AppResult<()> {
        let attachments = self
            .repository
            .list_prefix_owned(account_id, prefix)
            .await?;
        for attachment in attachments {
            self.delete(account_id, attachment.id).await?;
        }
        Ok(())
    }

    pub async fn delete_many_metadata(
        &self,
        account_id: i64,
        attachment_ids: &[i64],
    ) -> AppResult<u64> {
        self.repository
            .request_delete_many_owned(account_id, attachment_ids, "legacy deleteMany")
            .await
    }
}

fn browser_items(attachments: Vec<Attachment>, folder: Option<&str>) -> Vec<AttachmentBrowserItem> {
    let folder_prefix = folder
        .map(|folder| folder.trim_matches('/').replace('/', ","))
        .filter(|folder| !folder.is_empty());
    let mut folders = BTreeMap::<String, AttachmentBrowserItem>::new();
    let mut files = Vec::new();

    for attachment in attachments {
        let prefix = attachment.prefix_path.as_deref().unwrap_or("");
        match folder_prefix.as_deref() {
            Some(folder_prefix) => {
                if prefix == folder_prefix {
                    files.push(attachment.into());
                    continue;
                }
                let nested_prefix = format!("{folder_prefix},");
                if let Some(remainder) = prefix.strip_prefix(&nested_prefix)
                    && let Some(name) = remainder.split(',').next()
                    && !name.is_empty()
                {
                    folders
                        .entry(name.to_owned())
                        .or_insert_with(|| synthetic_folder(name));
                }
            }
            None => {
                if prefix.is_empty() || attachment.depth == Some(0) {
                    files.push(attachment.into());
                    continue;
                }
                if let Some(name) = prefix.split(',').next()
                    && !name.is_empty()
                {
                    folders
                        .entry(name.to_owned())
                        .or_insert_with(|| synthetic_folder(name));
                }
            }
        }
    }

    folders.into_values().chain(files).collect()
}

fn synthetic_folder(name: &str) -> AttachmentBrowserItem {
    AttachmentBrowserItem {
        id: None,
        path: format!("/api/file/{name}"),
        name: name.to_owned(),
        size: None,
        attachment_type: None,
        is_share: false,
        share_password: String::new(),
        note_id: None,
        sort_order: 0,
        created_at_millis: None,
        updated_at_millis: None,
        is_folder: true,
        folder_name: Some(name.to_owned()),
    }
}

fn replace_prefix(value: &str, old_prefix: &str, new_prefix: &str) -> String {
    if value == old_prefix {
        return new_prefix.to_owned();
    }
    value.strip_prefix(&format!("{old_prefix},")).map_or_else(
        || value.to_owned(),
        |suffix| {
            if new_prefix.is_empty() {
                suffix.to_owned()
            } else {
                format!("{new_prefix},{suffix}")
            }
        },
    )
}

fn validate_prefix(prefix: &str) -> AppResult<()> {
    if prefix.is_empty() {
        return Ok(());
    }
    for segment in prefix.split(',') {
        validate_browser_segment(segment)?;
    }
    Ok(())
}

fn validate_browser_segment(name: &str) -> AppResult<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(',')
        || name.chars().any(char::is_control)
    {
        return Err(AppError::InvalidInput(
            "invalid attachment browser path".to_owned(),
        ));
    }
    Ok(())
}

fn sanitize_upload_name(name: &str) -> String {
    let mut sanitized = String::with_capacity(name.len().min(200));
    let mut last_underscore = false;

    for ch in name.chars().take(180) {
        let invalid =
            ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        let mapped = if invalid || ch.is_whitespace() {
            '_'
        } else {
            ch
        };
        if mapped == '_' {
            if last_underscore {
                continue;
            }
            last_underscore = true;
        } else {
            last_underscore = false;
        }
        sanitized.push(mapped);
    }

    let sanitized = sanitized.trim_matches(['.', ' ', '_']).to_owned();
    if sanitized.is_empty() {
        "unnamed_file".to_owned()
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::{browser_items, replace_prefix, sanitize_upload_name};
    use crate::domain::attachment::Attachment;

    #[test]
    fn upload_name_preserves_unicode_and_sanitizes_reserved_characters() {
        assert_eq!(sanitize_upload_name("挽救 计划.epub"), "挽救_计划.epub");
        assert_eq!(sanitize_upload_name("a<b>|c.txt"), "a_b_c.txt");
        assert_eq!(sanitize_upload_name("   "), "unnamed_file");
    }

    #[test]
    fn prefix_replacement_is_segment_aware() {
        assert_eq!(
            replace_prefix("folder1,nested", "folder1", "renamed"),
            "renamed,nested"
        );
        assert_eq!(replace_prefix("folder10", "folder1", "renamed"), "folder10");
    }

    #[test]
    fn browser_synthesizes_top_level_folders() {
        let attachment = Attachment {
            id: 1,
            is_share: false,
            share_password: String::new(),
            name: "file.txt".to_owned(),
            path: "/api/file/folder/file.txt".to_owned(),
            size: "1".to_owned(),
            attachment_type: "text/plain".to_owned(),
            note_id: None,
            account_id: Some(1),
            sort_order: 0,
            created_at_millis: 0,
            updated_at_millis: 0,
            prefix_path: Some("folder".to_owned()),
            depth: Some(1),
            metadata: None,
        };
        let items = browser_items(vec![attachment], None);
        assert_eq!(items.len(), 1);
        assert!(items[0].is_folder);
        assert_eq!(items[0].folder_name.as_deref(), Some("folder"));
    }
}
