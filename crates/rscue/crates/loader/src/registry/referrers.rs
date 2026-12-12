//! OCI referrer pagination and fallback image indexes.

use std::collections::HashSet;

use serde::Deserialize;

use super::{
    OciDescriptor, OciGet, RegistryLocation, TAG_PAGE_SIZE, UreqOciRegistryClient,
    check_repository, digest_parts, repository_url, tags_error, tags_next_url,
};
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
            return Err(tags_error(
                loc,
                "invalid OCI request: badly formed digest".to_owned(),
            ));
        };
        let endpoint = repository_url(loc);
        let mut next = format!("{endpoint}/referrers/{digest}?n={TAG_PAGE_SIZE}");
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
                        match self
                            .get_raw_manifest(loc, &tag, None)
                            .map_err(|error| error.into_registry_error(loc))
                        {
                            Ok(raw) => {
                                descriptors.extend(parse_referrers(loc, &raw.bytes)?);
                            }
                            Err(LoaderError::RegistryError {
                                status: Some(404), ..
                            }) => {}
                            Err(error) => return Err(error),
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
