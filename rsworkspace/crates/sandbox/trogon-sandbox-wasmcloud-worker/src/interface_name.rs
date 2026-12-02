/// A component import or export name split as `namespace:package/interface@version`.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct InterfaceName<'a> {
    pub namespace: &'a str,
    pub package: &'a str,
    pub interface: &'a str,
    pub version: Option<&'a str>,
}

impl<'a> InterfaceName<'a> {
    /// Splits a name, or returns `None` when it is not shaped like an interface name.
    pub fn parse(name: &'a str) -> Option<Self> {
        let (path, version) = match name.split_once('@') {
            Some((path, version)) => (path, Some(version)),
            None => (name, None),
        };
        let (namespace, rest) = path.split_once(':')?;
        let (package, interface) = rest.split_once('/')?;
        if namespace.is_empty() || package.is_empty() || interface.is_empty() {
            return None;
        }
        Some(Self {
            namespace,
            package,
            interface,
            version,
        })
    }

    /// The first two version components, as in `0.3` for `0.3.1`.
    pub fn major_minor(&self) -> Option<(&'a str, &'a str)> {
        let version = self.version?;
        let mut parts = version.split(['.', '-', '+']);
        Some((parts.next()?, parts.next()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_versioned_name() {
        let name = InterfaceName::parse("wasi:cli/stdout@0.3.0").expect("parses");
        assert_eq!(name.namespace, "wasi");
        assert_eq!(name.package, "cli");
        assert_eq!(name.interface, "stdout");
        assert_eq!(name.major_minor(), Some(("0", "3")));
    }

    #[test]
    fn splits_a_release_candidate_version() {
        let name = InterfaceName::parse("wasi:cli/stdout@0.3.0-rc-2026-01-06").expect("parses");
        assert_eq!(name.major_minor(), Some(("0", "3")));
    }

    #[test]
    fn an_unversioned_name_has_no_major_minor() {
        let name = InterfaceName::parse("wasi:cli/stdout").expect("parses");
        assert_eq!(name.version, None);
        assert_eq!(name.major_minor(), None);
    }

    #[test]
    fn rejects_names_without_an_interface() {
        assert!(InterfaceName::parse("kebab-name").is_none());
        assert!(InterfaceName::parse("wasi:cli").is_none());
        assert!(InterfaceName::parse(":a/b").is_none());
    }
}
