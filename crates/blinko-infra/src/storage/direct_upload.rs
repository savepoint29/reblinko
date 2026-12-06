//! Direct upload transport. Never format SDK errors or signed URLs.
use super::S3Profile;
use blinko_core::{AppError, AppResult};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use object_store::{Attribute, GetOptions, ObjectStore, ObjectStoreExt, aws::AmazonS3, path::Path};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;
fn failed() -> AppError {
    AppError::unavailable("direct upload", "object operation failed")
}
fn mac(key: &[u8], value: &[u8]) -> AppResult<Vec<u8>> {
    let mut h = Hmac::<Sha256>::new_from_slice(key).map_err(|_| failed())?;
    h.update(value);
    Ok(h.finalize().into_bytes().to_vec())
}
fn encode(value: &str, path: bool) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || path && b == b'/' {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
static PUBLICATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
pub struct DirectUploadStorage {
    store: AmazonS3,
    profile: S3Profile,
}
impl DirectUploadStorage {
    pub fn new(profile: &S3Profile) -> AppResult<Self> {
        Ok(Self {
            store: profile.build_store()?,
            profile: profile.clone(),
        })
    }
    fn path(key: &str) -> AppResult<Path> {
        Path::parse(key).map_err(|_| failed())
    }
    pub async fn sign(&self, stage: &str, id: Uuid, size: u64, mime: &str) -> AppResult<String> {
        // object_store 0.14.2 rejects and omits Content-Length in its signer.
        // Keep this narrowly scoped: static profile credentials, PUT, five minutes.
        // Header values are ASCII tokens validated at reservation; no client keys.
        if stage != format!(".blinko-staging/direct/{id}")
            || size > 100 * 1024 * 1024
            || mime.is_empty()
            || mime.bytes().any(|b| b <= 32 || b >= 127)
        {
            return Err(failed());
        }
        Self::path(stage)?;
        let now = chrono::Utc::now();
        let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let mut endpoint = self.profile.effective_endpoint()?;
        let raw_path = if self.profile.addressing_style == super::AddressingStyle::Path {
            format!("/{}/{stage}", self.profile.bucket)
        } else {
            format!("/{stage}")
        };
        let path = encode(&raw_path, true);
        let host = &endpoint[url::Position::BeforeHost..url::Position::AfterPort];
        let signed = "content-length;content-type;host;if-none-match;x-amz-meta-blinko-session";
        let headers = format!(
            "content-length:{size}\ncontent-type:{mime}\nhost:{host}\nif-none-match:*\nx-amz-meta-blinko-session:{id}\n"
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.profile.region);
        let mut query = std::collections::BTreeMap::new();
        query.insert("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned());
        query.insert(
            "X-Amz-Credential",
            format!("{}/{}", self.profile.access_key_id, scope),
        );
        query.insert("X-Amz-Date", stamp.clone());
        query.insert("X-Amz-Expires", "300".to_owned());
        query.insert("X-Amz-SignedHeaders", signed.to_owned());
        let query = query
            .into_iter()
            .map(|(k, v)| format!("{}={}", encode(k, false), encode(&v, false)))
            .collect::<Vec<_>>()
            .join("&");
        let canonical = format!("PUT\n{path}\n{query}\n{headers}\n{signed}\nUNSIGNED-PAYLOAD");
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        );
        let date_key = mac(
            format!("AWS4{}", self.profile.secret_access_key).as_bytes(),
            date.as_bytes(),
        )?;
        let region_key = mac(&date_key, self.profile.region.as_bytes())?;
        let service_key = mac(&region_key, b"s3")?;
        let signing_key = mac(&service_key, b"aws4_request")?;
        let signature = hex::encode(mac(&signing_key, string_to_sign.as_bytes())?);
        endpoint.set_path(&path);
        endpoint.set_query(Some(&format!("{query}&X-Amz-Signature={signature}")));
        Ok(endpoint.to_string())
    }
    pub async fn verify(&self, key: &str, id: Uuid, size: u64, mime: &str) -> AppResult<String> {
        let object = self
            .store
            .get_opts(&Self::path(key)?, GetOptions::default())
            .await
            .map_err(|_| {
                AppError::unavailable("direct upload", "object verification read failed")
            })?;
        if object.meta.size != size
            || object
                .attributes
                .get(&Attribute::ContentType)
                .map(|v| v.as_ref())
                != Some(mime)
            || object
                .attributes
                .get(&Attribute::Metadata("blinko-session".into()))
                .map(|v| v.as_ref())
                != Some(id.to_string().as_str())
        {
            return Err(AppError::InvalidInput(
                "uploaded object metadata mismatch".into(),
            ));
        }
        let mut bytes = 0u64;
        let mut hash = Sha256::new();
        let mut stream = object.into_stream();
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), stream.next())
            .await
            .map_err(|_| failed())?
        {
            let chunk = chunk.map_err(|_| failed())?;
            bytes = bytes.checked_add(chunk.len() as u64).ok_or_else(failed)?;
            if bytes > size {
                return Err(AppError::InvalidInput(
                    "uploaded object exceeds expected size".into(),
                ));
            }
            hash.update(chunk);
        }
        if bytes != size {
            return Err(AppError::InvalidInput(
                "uploaded object size mismatch".into(),
            ));
        }
        Ok(hex::encode(hash.finalize()))
    }
    pub async fn publish(
        &self,
        stage: &str,
        target: &str,
        id: Uuid,
        size: u64,
        mime: &str,
    ) -> AppResult<()> {
        let _permit = tokio::time::timeout(Duration::from_secs(60), PUBLICATIONS.acquire())
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
        // SDK conditional multipart copy loses metadata. Use a bounded conditional
        // PutObject so the publication carries the immutable session receipt.
        let object = self.store.get(&Self::path(stage)?).await.map_err(|_| {
            AppError::unavailable("direct upload", "publication source read failed")
        })?;
        if object.meta.size != size || size > 100 * 1024 * 1024 {
            return Err(failed());
        }
        let mut stream = object.into_stream();
        let mut body = bytes::BytesMut::with_capacity(usize::try_from(size).map_err(|_| failed())?);
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), stream.next())
            .await
            .map_err(|_| failed())?
        {
            let chunk = chunk.map_err(|_| failed())?;
            if (body.len() as u64).saturating_add(chunk.len() as u64) > size {
                return Err(failed());
            }
            body.extend_from_slice(&chunk);
        }
        if body.len() as u64 != size {
            return Err(failed());
        }
        let mut attributes = object_store::Attributes::new();
        attributes.insert(Attribute::ContentType, mime.to_owned().into());
        attributes.insert(
            Attribute::Metadata("blinko-session".into()),
            id.to_string().into(),
        );
        self.store
            .put_opts(
                &Self::path(target)?,
                body.freeze().into(),
                object_store::PutOptions {
                    mode: object_store::PutMode::Create,
                    attributes,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| {
                AppError::unavailable("direct upload", "conditional publication failed")
            })?;
        Ok(())
    }
    pub async fn exists(&self, key: &str) -> AppResult<bool> {
        match self.store.head(&Self::path(key)?).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(_) => Err(AppError::unavailable(
                "direct upload",
                "object existence check failed",
            )),
        }
    }
    pub async fn cleanup(&self, key: &str) -> AppResult<()> {
        self.store
            .delete(&Self::path(key)?)
            .await
            .map_err(|_| failed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn presigns_exact_headers_and_special_path() {
        for style in [
            super::super::AddressingStyle::Path,
            super::super::AddressingStyle::Virtual,
        ] {
            let profile = S3Profile {
                id: "test".into(),
                endpoint: "https://s3.example.test".into(),
                bucket: "owned-bucket".into(),
                region: "us-east-1".into(),
                access_key_id: "fixture-key".into(),
                secret_access_key: "fixture-secret".into(),
                addressing_style: style,
                ..Default::default()
            };
            let storage = DirectUploadStorage::new(&profile).unwrap();
            let url = storage
                .sign(
                    &format!(".blinko-staging/direct/{}", Uuid::nil()),
                    Uuid::nil(),
                    7,
                    "text/plain",
                )
                .await
                .unwrap();
            let parsed = url::Url::parse(&url).unwrap();
            assert_eq!(
                encode("历史%25/a b.txt", true),
                "%E5%8E%86%E5%8F%B2%2525/a%20b.txt"
            );
            let query: std::collections::HashMap<_, _> =
                parsed.query_pairs().into_owned().collect();
            assert_eq!(query["X-Amz-Expires"], "300");
            assert_eq!(
                query["X-Amz-SignedHeaders"],
                "content-length;content-type;host;if-none-match;x-amz-meta-blinko-session"
            );
            if style == super::super::AddressingStyle::Path {
                assert_eq!(parsed.host_str(), Some("s3.example.test"));
                assert!(parsed.path().starts_with("/owned-bucket/"));
            } else {
                assert_eq!(parsed.host_str(), Some("owned-bucket.s3.example.test"));
                assert!(parsed.path().starts_with("/.blinko-staging/"));
            }
        }
    }
}
