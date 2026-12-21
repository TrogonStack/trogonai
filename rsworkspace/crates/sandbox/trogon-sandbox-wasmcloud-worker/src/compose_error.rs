/// Why the guest, stdio and runner could not be composed into one component.
#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    /// One of the three components could not be read as a component.
    #[error("the {role} component could not be loaded: {source}")]
    Package {
        /// Which of `stdio`, `guest` or `runner` it was.
        role: &'static str,
        /// What the component reader said.
        source: anyhow::Error,
    },
    /// A component could not be registered in the graph.
    #[error("registering a component in the composition graph failed: {0}")]
    Register(#[from] wac_graph::RegisterPackageError),
    /// An instance export could not be aliased, usually because the component lacks it.
    #[error("aliasing an export failed: {0}")]
    Alias(#[from] wac_graph::AliasError),
    /// An instantiation argument did not fit the import it was wired to.
    #[error("wiring an instantiation argument failed: {0}")]
    Argument(#[from] wac_graph::InstantiationArgumentError),
    /// The handler could not be exported.
    #[error("exporting the handler failed: {0}")]
    Export(#[from] wac_graph::ExportError),
    /// The graph could not be encoded.
    #[error("encoding the composition failed: {0}")]
    Encode(#[from] wac_graph::EncodeError),
    /// The composed component does not validate.
    #[error("the composed component is invalid: {0}")]
    Invalid(wasmparser::BinaryReaderError),
    /// The composed component does not export `wasi:http/handler@0.3.0`.
    #[error("the composed component does not export wasi:http/handler@0.3.0")]
    MissingHandler,
    /// The composed component still imports something that is not WASI.
    #[error("the composed component imports {0}, which is not a WASI interface")]
    ForeignImport(String),
}
