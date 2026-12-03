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
mod tests;
