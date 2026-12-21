use crate::{AdmittedSpec, PublishedImage};

/// A spec that passed admission and the image its guest was published as.
pub(crate) struct Prepared {
    pub(crate) spec: AdmittedSpec,
    pub(crate) image: PublishedImage,
}
