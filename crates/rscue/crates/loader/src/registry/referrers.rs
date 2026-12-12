//! OCI referrer pagination and fallback image indexes.

use std::collections::HashSet;

use serde::Deserialize;

use ureq::http::StatusCode;

use super::{
    BADLY_FORMED_DIGEST, OciDescriptor, OciGet, RegistryLocation, TAG_PAGE_SIZE,
    UreqOciRegistryClient, check_oci_get, check_repository, digest_parts, has_wire_error,
    oci_get_error, read_raw_manifest, repository_url, tags_error, tags_next_url,
};
use crate::auth::read_http_body;
use crate::auth::scope::Scope;
use crate::error::LoaderError;

impl UreqOciRegistryClient {
    pub(super) fn referrers_at(
        &self,
        loc: &RegistryLocation,
        digest: &str,
    ) -> Result<Vec<OciDescriptor>, LoaderError> {
        check_repository(loc)?;
        let Some((algorithm, encoded)) = digest_parts(digest) else {
            return Err(tags_error(loc, BADLY_FORMED_DIGEST.to_owned()));
        };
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
                match self.get_with_oci_auth(loc, &next, scope, OciGet::Manifest, None) {
                    Ok(response) => response,
                    Err(LoaderError::RegistryError {
                        status: Some(404), ..
                    }) => {
                        // Older registries expose the OCI image index at a fallback tag.
                        let tag = format!("{algorithm}-{}", &encoded[..64]);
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

    /// Fetches the referrers tag, treating only `MANIFEST_UNKNOWN` as an absent index,
    /// as ociclient does.
    fn referrers_tag(
        &self,
        loc: &RegistryLocation,
        tag: &str,
    ) -> Result<Option<Vec<u8>>, LoaderError> {
        let url = format!("{}/manifests/{tag}", repository_url(loc));
        let scope = Scope::repository_pull(&loc.repository);
        let mut response = self.send_oci_get(loc, &url, &scope, OciGet::Manifest)?;
        if response.status() == StatusCode::NOT_FOUND {
            let body = read_http_body(&mut response, 64 * 1024).unwrap_or_default();
            if has_wire_error(&body, "MANIFEST_UNKNOWN") {
                return Ok(None);
            }
            return Err(oci_get_error(
                loc,
                StatusCode::NOT_FOUND,
                &body,
                response.headers(),
                None,
            ));
        }
        let response = check_oci_get(loc, response, OciGet::Manifest, None)?;
        let raw = read_raw_manifest(response).map_err(|error| error.into_registry_error(loc))?;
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
