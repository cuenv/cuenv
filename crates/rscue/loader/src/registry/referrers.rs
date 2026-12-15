//! OCI referrer pagination and fallback image indexes.

use std::collections::HashSet;

use serde::Deserialize;

use super::{
    BADLY_FORMED_DIGEST, OciDescriptor, OciGet, OciMirrorDestination, RegistryLocation,
    TAG_PAGE_SIZE, UreqOciRegistryClient, check_oci_get, check_repository, digest_parts,
    has_wire_error, oci_get_error, read_raw_manifest, repository_url, tags_error, tags_next_url,
};
use crate::auth::read_http_body;
use crate::auth::scope::Scope;
use crate::error::LoaderError;
use crate::registry::{
    CheckOciGetArgs, OciGetErrorArgs, UreqOciRegistryClientGetOciResponseArgs,
    UreqOciRegistryClientGetWithOciAuthArgs, UreqOciRegistryClientSendOciGetArgs,
};

const IMAGE_INDEX: &str = "application/vnd.oci.image.index.v1+json";

fn fallback_tag(loc: &RegistryLocation, digest: &str) -> Result<String, LoaderError> {
    let Some((algorithm, encoded)) = digest_parts(digest) else {
        return Err(tags_error(loc, BADLY_FORMED_DIGEST.to_owned()));
    };
    Ok(format!("{algorithm}-{}", &encoded[..64]))
}

impl UreqOciRegistryClient {
    pub(super) fn referrers_at(
        &self,
        loc: &RegistryLocation,
        digest: &str,
    ) -> Result<Vec<OciDescriptor>, LoaderError> {
        check_repository(loc)?;
        let tag = fallback_tag(loc, digest)?;
        let endpoint = repository_url(loc);
        // Like ociclient, request the default page size without sending `n`.
        let mut next = format!("{endpoint}/referrers/{digest}");
        let pull = Scope::repository_pull(&loc.repository);
        let unscoped = Scope::default();
        let mut scope = &pull;
        let mut seen = HashSet::new();
        let mut descriptors = Vec::new();
        loop {
            if !seen.insert(next.clone()) {
                return Err(tags_error(loc, "repeated pagination URL".to_owned()));
            }
            let (bytes, headers, response_url) =
                match self.get_with_oci_auth(UreqOciRegistryClientGetWithOciAuthArgs {
                    loc,
                    url: &next,
                    required: scope,
                    resource: OciGet::Manifest,
                    lookup: None,
                }) {
                    Ok(response) => response,
                    Err(LoaderError::RegistryError {
                        status: Some(404), ..
                    }) => {
                        // Older registries expose the OCI image index at a fallback tag.
                        if let Some(index) = self.referrers_tag(loc, &tag)? {
                            descriptors.extend(parse_referrers(loc, &index)?);
                        }
                        break;
                    }
                    Err(error) => return Err(error),
                };
            let items = parse_referrers(loc, &bytes)?;
            let paginate = items.len() == TAG_PAGE_SIZE;
            descriptors.extend(items);
            let Some(link) = headers
                .get("link")
                .and_then(|value| value.to_str().ok())
                .filter(|link| paginate && !link.is_empty())
            else {
                break;
            };
            scope = &unscoped;
            next = tags_next_url(&response_url, link).map_err(|error| {
                tags_error(loc, format!("invalid Link header in response: {error}"))
            })?;
        }
        Ok(descriptors)
    }

    pub(super) fn update_referrers_tag(
        &self,
        loc: &RegistryLocation,
        subject: &str,
        referrers: &[OciDescriptor],
    ) -> Result<(), LoaderError> {
        check_repository(loc)?;
        let tag = fallback_tag(loc, subject)?;
        let url = format!("{}/referrers/{subject}", repository_url(loc));
        let pull = Scope::repository_pull(&loc.repository);
        match self.get_oci_response(UreqOciRegistryClientGetOciResponseArgs {
            loc,
            url: &url,
            required: &pull,
            resource: OciGet::Manifest,
            lookup: None,
        }) {
            Ok(_) => return Ok(()), // The registry maintains the index itself.
            Err(LoaderError::RegistryError {
                status: Some(404), ..
            }) => {}
            Err(error) => return Err(error),
        }

        // Keep fields outside OciDescriptor (e.g. annotations) on existing entries.
        let json_error = |error| tags_error(loc, format!("invalid referrers index: {error}"));
        let mut index: serde_json::Value = match self.referrers_tag(loc, &tag)? {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(json_error)?,
            None => serde_json::json!({
                "schemaVersion": 2,
                "mediaType": IMAGE_INDEX,
                "manifests": [],
            }),
        };
        let manifests = index
            .get_mut("manifests")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| {
                tags_error(
                    loc,
                    "invalid referrers index: missing manifests array".into(),
                )
            })?;
        let mut seen: HashSet<_> = manifests
            .iter()
            .filter_map(|item| item.get("digest")?.as_str().map(str::to_owned))
            .collect();
        let initial_len = manifests.len();
        for descriptor in referrers {
            if seen.insert(descriptor.digest.clone()) {
                manifests.push(serde_json::to_value(descriptor).map_err(json_error)?);
            }
        }
        if manifests.len() == initial_len {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&index).map_err(json_error)?;
        self.push_manifest_with_media_type(
            &RegistryLocation { tag, ..loc.clone() },
            &bytes,
            IMAGE_INDEX,
        )
    }

    /// Fetches the referrers tag, treating only `MANIFEST_UNKNOWN` as an absent index,
    /// as ociclient does.
    fn referrers_tag(
        &self,
        loc: &RegistryLocation,
        tag: &str,
    ) -> Result<Option<Vec<u8>>, LoaderError> {
        let url = format!("{}/manifests/{tag}", repository_url(loc));
        let scope = Scope::repository_pull(&loc.repository);
        let mut response = self.send_oci_get(UreqOciRegistryClientSendOciGetArgs {
            loc,
            url: &url,
            required: &scope,
            resource: OciGet::Manifest,
        })?;
        let status = response.status();
        if !status.is_success() {
            let body = read_http_body(&mut response, 64 * 1024).unwrap_or_default();
            // Like `errors.Is(err, ErrManifestUnknown)` on any OCI error response.
            if has_wire_error(&body, response.headers(), "MANIFEST_UNKNOWN") {
                return Ok(None);
            }
            return Err(oci_get_error(OciGetErrorArgs {
                loc,
                status,
                body: &body,
                headers: response.headers(),
                lookup: None,
            }));
        }
        let response = check_oci_get(CheckOciGetArgs {
            loc,
            response,
            resource: OciGet::Manifest,
            lookup: None,
        })?;
        let raw =
            read_raw_manifest(loc, response, tag).map_err(|error| error.into_loader_error())?;
        Ok(Some(raw.bytes))
    }
}

fn parse_referrers(
    loc: &RegistryLocation,
    bytes: &[u8],
) -> Result<Vec<OciDescriptor>, LoaderError> {
    #[derive(Deserialize)]
    struct Index {
        manifests: Option<Vec<OciDescriptor>>,
    }
    serde_json::from_slice::<Index>(bytes)
        .map(|index| index.manifests.unwrap_or_default())
        .map_err(|error| tags_error(loc, format!("cannot unmarshal referrers response: {error}")))
}
