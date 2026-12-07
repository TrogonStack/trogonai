use super::*;

#[derive(Clone, Debug, PartialEq)]
struct TestArgs {
    prefix: String,
}

#[test]
fn fixed_args_returns_provided_value() {
    let args = FixedArgs(TestArgs {
        prefix: "test".to_string(),
    });
    let result = args.parse_args();
    assert_eq!(result.prefix, "test");
}

#[cfg(feature = "clap")]
mod secret_value_parser {
    use std::str::FromStr;

    use clap::builder::TypedValueParser;
    use clap::error::ErrorKind;

    use crate::SecretValueParser;

    #[derive(Clone, Debug, PartialEq)]
    struct Pin(String);

    impl FromStr for Pin {
        type Err = &'static str;

        fn from_str(value: &str) -> Result<Self, Self::Err> {
            if value.len() == 4 {
                Ok(Self(value.to_string()))
            } else {
                Err("a pin has four digits")
            }
        }
    }

    fn parse(value: &str) -> Result<Pin, clap::Error> {
        let mut cmd = clap::Command::new("test").arg(clap::Arg::new("pin").long("pin"));
        cmd.build();
        let arg = cmd.get_arguments().find(|arg| arg.get_id() == "pin");
        SecretValueParser::<Pin>::new().parse_ref(&cmd, arg, value.as_ref())
    }

    #[test]
    fn an_accepted_value_parses() {
        assert_eq!(parse("1234").ok(), Some(Pin("1234".to_string())));
    }

    #[test]
    fn a_rejected_value_is_reported_without_quoting_it() {
        let Err(error) = parse("98765") else {
            panic!("a five-digit pin was accepted");
        };
        let rendered = error.to_string();

        assert_eq!(error.kind(), ErrorKind::ValueValidation);
        assert!(!rendered.contains("98765"), "{rendered}");
        assert!(rendered.contains("--pin"), "{rendered}");
        assert!(rendered.contains("a pin has four digits"), "{rendered}");
    }
}
