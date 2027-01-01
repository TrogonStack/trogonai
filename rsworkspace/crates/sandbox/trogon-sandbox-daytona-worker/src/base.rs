use trogon_sandbox_contract::{LeaseError, ProviderKind, SandboxImage};

use crate::constants::{MAX_ID_LEN, MAX_SNAPSHOT_NAME_LEN};

/// A Daytona v2 image name or ID.
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct Base(String);

pub(crate) fn valid_image_name(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "sbx_",
        "vol_",
        "fn_",
        "img_",
        "snap_",
        "snap-",
        "build-",
        "refs",
        "by-digest",
        "prj-",
        "glb-",
    ];
    !name.is_empty()
        && name.len() <= MAX_SNAPSHOT_NAME_LEN
        && !name.starts_with('.')
        && !matches!(name, "cache" | "search")
        && !RESERVED.iter().any(|prefix| name.starts_with(prefix))
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub(crate) fn valid_image_reference(value: &str) -> bool {
    match value.strip_prefix("img_") {
        Some(id) => {
            !id.is_empty()
                && value.len() <= MAX_ID_LEN
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }
        None => valid_image_name(value),
    }
}

impl Base {
    pub(crate) fn for_image(image: &SandboxImage, default_snapshot: &str) -> Result<Self, LeaseError> {
        let name = match image {
            SandboxImage::Registry {
                pull_secret: Some(_), ..
            } => {
                return Err(LeaseError::InvalidSpec {
                    reason: "Daytona uses project images and cannot use a registry pull secret".to_owned(),
                });
            }
            SandboxImage::Registry { reference, .. } => {
                let image = reference.allowlist_string();
                if image.is_empty() {
                    default_snapshot.to_owned()
                } else {
                    image
                }
            }
            SandboxImage::NativeSnapshot { reference } => {
                if reference.provider != ProviderKind::Daytona {
                    return Err(LeaseError::InvalidSpec {
                        reason: "native snapshot belongs to a different provider".to_owned(),
                    });
                }
                reference.id.as_str().to_owned()
            }
            _ => {
                return Err(LeaseError::SnapshotUnsupported {
                    provider: ProviderKind::Daytona,
                    reason: "Daytona needs a project image or a native Daytona receipt".to_owned(),
                });
            }
        };
        if !valid_image_reference(&name) {
            return Err(LeaseError::InvalidSpec {
                reason: "expected a Daytona v2 image name or image ID".to_owned(),
            });
        }
        Ok(Self(name))
    }

    pub(crate) fn into_name(self) -> String {
        self.0
    }
}

#[cfg(test)]
mod tests;
