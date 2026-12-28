/// Takes `exec --` as the guest's busybox does. The `dash` that is `/bin/sh` on Debian does not.
pub(super) const SHELL: &str = "/bin/bash";
