use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_atlas_client::manifest;

#[cfg(feature = "native-analysis")]
mod analysis;
mod bundle;

const MAX_PATHS: usize = 32;
const MAX_PATH_BYTES: usize = 4096;
const MAX_FILE_BYTES: usize = 1 << 20;
const MAX_TOTAL_BYTES: usize = 4 << 20;
const MAX_OUTPUT_BYTES: usize = 32 << 20;
const OWNER_REVISION: &str = "1b65d3f694d4d68b4152a72921da60752d1e6aed";

#[derive(Serialize)]
struct Inspection {
    schema: u32,
    owner_revision: &'static str,
    input_kind: &'static str,
    authenticity: &'static str,
    approval: &'static str,
    source_correspondence: &'static str,
    mathematical_verification: bool,
    sources: Vec<Source>,
}

#[derive(Serialize)]
struct Source {
    ordinal: usize,
    sha256: String,
    entities: Vec<Value>,
}

#[derive(Debug)]
enum Failure {
    InputCount,
    InputPath,
    InputFile,
    InputSize,
    Manifest,
    TrustedKey,
    Bundle,
    SnapshotCorrespondence,
    #[cfg(feature = "native-analysis")]
    AnalysisScope,
    #[cfg(feature = "native-analysis")]
    AnalysisResponse,
    #[cfg(not(feature = "native-analysis"))]
    AnalysisUnavailable,
    Arguments,
    OutputSize,
    OutputUnavailable,
}

impl Failure {
    fn category(&self) -> &'static str {
        match self {
            Self::InputCount => "input-count",
            Self::InputPath => "input-path",
            Self::InputFile => "input-file",
            Self::InputSize => "input-size",
            Self::Manifest => "unsupported-or-invalid-native-manifest",
            Self::TrustedKey => "invalid-trusted-public-key",
            Self::Bundle => "untrusted-or-invalid-native-bundle",
            Self::SnapshotCorrespondence => "native-snapshot-entry-mismatch",
            #[cfg(feature = "native-analysis")]
            Self::AnalysisScope => "native-analysis-scope-unsupported",
            #[cfg(feature = "native-analysis")]
            Self::AnalysisResponse => "native-analysis-response-unavailable",
            #[cfg(not(feature = "native-analysis"))]
            Self::AnalysisUnavailable => "native-analysis-feature-unavailable",
            Self::Arguments => "invalid-arguments",
            Self::OutputSize => "output-size",
            Self::OutputUnavailable => "output-unavailable",
        }
    }
}

fn inspect(paths: Vec<PathBuf>) -> Result<Vec<u8>, Failure> {
    if paths.is_empty() || paths.len() > MAX_PATHS {
        return Err(Failure::InputCount);
    }
    let mut total = 0;
    let mut sources = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let bytes = read_input(path, MAX_FILE_BYTES)?;
        total += bytes.len();
        if bytes.len() > MAX_FILE_BYTES || total > MAX_TOTAL_BYTES {
            return Err(Failure::InputSize);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| Failure::Manifest)?;
        let entities = native_entities(text)?;
        sources.push(Source {
            ordinal: index + 1,
            sha256: hex::encode(Sha256::digest(&bytes)),
            entities,
        });
    }
    let report = Inspection {
        schema: 1,
        owner_revision: OWNER_REVISION,
        input_kind: "raw-native-manifests",
        authenticity: "unattested",
        approval: "none",
        source_correspondence: "unproved",
        mathematical_verification: false,
        sources,
    };
    encode(&report)
}

fn read_input(path: &std::path::Path, limit: usize) -> Result<Vec<u8>, Failure> {
    if path.as_os_str().as_encoded_bytes().len() > MAX_PATH_BYTES {
        return Err(Failure::InputPath);
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| Failure::InputFile)?;
    if !metadata.file_type().is_file() {
        return Err(Failure::InputFile);
    }
    if metadata.len() > limit as u64 {
        return Err(Failure::InputSize);
    }
    let file = fs::File::open(path).map_err(|_| Failure::InputFile)?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::InputFile)?;
    if bytes.len() > limit {
        return Err(Failure::InputSize);
    }
    Ok(bytes)
}

fn native_entities(text: &str) -> Result<Vec<Value>, Failure> {
    manifest::parse_str(text, "input")
        .map_err(|_| Failure::Manifest)?
        .iter()
        .map(|document| {
            manifest::entity_json_value(&document.entity).map_err(|_| Failure::Manifest)
        })
        .collect()
}

fn encode(report: &impl Serialize) -> Result<Vec<u8>, Failure> {
    let mut output = serde_json::to_vec(report).map_err(|_| Failure::OutputUnavailable)?;
    if output.len() > MAX_OUTPUT_BYTES {
        return Err(Failure::OutputSize);
    }
    output.push(b'\n');
    Ok(output)
}

fn main() -> ExitCode {
    let paths = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if paths.len() == 1 && paths[0].as_os_str() == "--help" {
        return match io::stdout().write_all(b"Usage: trogon-atlas-inspect PATH [PATH ...]\n       trogon-atlas-inspect --bundle PATH --trusted-key PATH [--analyze]\nInspect native Atlas manifests offline. Raw inputs are unattested; bundle mode requires a trusted public key. The optional native-analysis build feature enables --analyze for scoped offline model and scenario checks. Neither mode grants approval or implementation proof.\n") {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let result = if paths
        .first()
        .is_some_and(|path| path.as_os_str() == "--bundle")
    {
        if paths.len() == 4 && paths[2].as_os_str() == "--trusted-key" {
            bundle::inspect(&paths[1], &paths[3], false)
        } else if paths.len() == 5
            && paths[2].as_os_str() == "--trusted-key"
            && paths[4].as_os_str() == "--analyze"
        {
            bundle::inspect(&paths[1], &paths[3], true)
        } else {
            Err(Failure::Arguments)
        }
    } else if paths.iter().any(|path| path.as_os_str() == "--analyze") {
        Err(Failure::Arguments)
    } else {
        inspect(paths)
    };
    let result = result.and_then(|output| {
        io::stdout()
            .lock()
            .write_all(&output)
            .map_err(|_| Failure::OutputUnavailable)
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "Atlas inspection failed: {}",
                error.category()
            );
            ExitCode::from(2)
        }
    }
}
