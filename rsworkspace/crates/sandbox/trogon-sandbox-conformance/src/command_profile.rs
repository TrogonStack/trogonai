/// Argv the shell checks send for utilities a worker may or may not provide as host binaries.
///
/// The default profile keeps the historical POSIX names, so native workers and every other provider
/// still run `echo`, `false`, `pwd`, `printenv`, `cat` and `sleep`. A fixture that uploads a
/// replacement executable points these helpers at that path without changing the checks'
/// assertions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandProfile {
    echo: Vec<String>,
    false_cmd: Vec<String>,
    pwd: Vec<String>,
    printenv: Vec<String>,
    cat: Vec<String>,
    sleep: Vec<String>,
}

impl CommandProfile {
    /// POSIX utility names resolved by the worker's command launcher.
    #[must_use]
    pub fn posix() -> Self {
        Self {
            echo: vec!["echo".to_owned()],
            false_cmd: vec!["false".to_owned()],
            pwd: vec!["pwd".to_owned()],
            printenv: vec!["printenv".to_owned()],
            cat: vec!["cat".to_owned()],
            sleep: vec!["sleep".to_owned()],
        }
    }

    /// Same utilities, dispatched through an uploaded multi-call executable.
    #[must_use]
    pub fn uploaded(path: &str) -> Self {
        prefix_posix(Self::posix(), path)
    }
}

fn prefix_posix(posix: CommandProfile, path: &str) -> CommandProfile {
    CommandProfile {
        echo: prepend(&posix.echo, path),
        false_cmd: prepend(&posix.false_cmd, path),
        pwd: prepend(&posix.pwd, path),
        printenv: prepend(&posix.printenv, path),
        cat: prepend(&posix.cat, path),
        sleep: prepend(&posix.sleep, path),
    }
}

fn prepend(argv: &[String], path: &str) -> Vec<String> {
    debug_assert!(!path.is_empty(), "uploaded utility path");
    let mut uploaded = Vec::with_capacity(argv.len() + 1);
    uploaded.push(path.to_owned());
    uploaded.extend(argv.iter().cloned());
    uploaded
}

impl CommandProfile {
    #[must_use]
    pub fn echo(&self, text: &str) -> Vec<String> {
        let mut argv = self.echo.clone();
        argv.push(text.to_owned());
        argv
    }

    #[must_use]
    pub fn false_cmd(&self) -> Vec<String> {
        self.false_cmd.clone()
    }

    #[must_use]
    pub fn pwd(&self) -> Vec<String> {
        self.pwd.clone()
    }

    #[must_use]
    pub fn printenv(&self, name: &str) -> Vec<String> {
        let mut argv = self.printenv.clone();
        argv.push(name.to_owned());
        argv
    }

    #[must_use]
    pub fn cat(&self) -> Vec<String> {
        self.cat.clone()
    }

    #[must_use]
    pub fn cat_file(&self, path: &str) -> Vec<String> {
        let mut argv = self.cat.clone();
        argv.push(path.to_owned());
        argv
    }

    #[must_use]
    pub fn sleep(&self, seconds: &str) -> Vec<String> {
        let mut argv = self.sleep.clone();
        argv.push(seconds.to_owned());
        argv
    }
}

impl Default for CommandProfile {
    fn default() -> Self {
        Self::posix()
    }
}

#[cfg(test)]
mod tests;
