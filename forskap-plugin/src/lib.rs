//! Static v0 artifact handling shared by the CLI and daemon.
mod validate;

use forskap_api::{
    admin::PluginErrorCode,
    plugin::{Manifest, ValidationError},
};
use sha2::{Digest, Sha256};
use wasm_encoder::{CustomSection, Section};
use wasmparser::{Parser, Payload, types::EntityType};

pub use validate::{identity_fields, manifest as validate_manifest};

pub const MAX_ARTIFACT: usize = 48 << 20;
pub const MAX_MESSAGE: usize = 8 << 20;
pub const MAX_MEMORY: usize = 128 << 20;
pub const MAX_TABLE_ELEMENTS: usize = 100_000;
pub const MAX_TABLES: usize = 2;
pub const MAX_DAYS: u32 = 3660;
pub const PROTOCOL: &str = "v0";
const MANIFEST: &str = "forskap.manifest";
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("expected a WebAssembly module")]
    NotModule,
    #[error("initial Wasm memory or table exceeds plugin limits")]
    InitialSize,
    #[error("invalid plugin module: {0}")]
    Parse(#[from] wasmparser::BinaryReaderError),
    #[error("expected a WASI command exporting _start() with no arguments or results")]
    MissingEntryPoint,
    #[error("missing exported Wasm memory named memory")]
    MissingMemory,
    #[error("missing forskap.manifest section")]
    MissingManifest,
    #[error("duplicate forskap.manifest section")]
    DuplicateManifest,
    #[error("module already contains forskap.manifest")]
    AlreadyBuilt,
    #[error("invalid plugin manifest: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error(transparent)]
    Validation(#[from] ValidationError),
    #[error("{0}")]
    InvalidManifest(String),
    #[error("plugin manifest exceeds 8 MiB")]
    ManifestTooLarge,
    #[error("plugin artifact exceeds 48 MiB")]
    ArtifactTooLarge,
}

impl Error {
    pub fn code(&self) -> PluginErrorCode {
        use PluginErrorCode as Code;
        match self {
            Self::NotModule | Self::Parse(_) | Self::MissingEntryPoint | Self::MissingMemory => {
                Code::invalid_artifact
            }
            Self::InitialSize | Self::ArtifactTooLarge | Self::ManifestTooLarge => {
                Code::limit_exceeded
            }
            _ => Code::invalid_manifest,
        }
    }
}

pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn manifest_section(bytes: &[u8]) -> Result<Option<&[u8]>> {
    if bytes.len() > MAX_ARTIFACT {
        return Err(Error::ArtifactTooLarge);
    }
    if !Parser::is_core_wasm(bytes) {
        return Err(Error::NotModule);
    }
    let mut section = None;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::MemorySection(memories) => {
                if memories.count() > 1 {
                    return Err(Error::InitialSize);
                }
                for memory in memories {
                    if memory?.initial > (MAX_MEMORY >> 16) as u64 {
                        return Err(Error::InitialSize);
                    }
                }
            }
            Payload::TableSection(tables) => {
                if tables.count() > MAX_TABLES as u32 {
                    return Err(Error::InitialSize);
                }
                for table in tables {
                    if table?.ty.initial > MAX_TABLE_ELEMENTS as u64 {
                        return Err(Error::InitialSize);
                    }
                }
            }
            Payload::CustomSection(custom) if custom.name() == MANIFEST => {
                if section.is_some() {
                    return Err(Error::DuplicateManifest);
                }
                if custom.data().len() > MAX_MESSAGE {
                    return Err(Error::ManifestTooLarge);
                }
                section = Some(custom.data());
            }
            _ => {}
        }
    }
    Ok(section)
}

fn decode_manifest(data: &[u8]) -> Result<Manifest> {
    if data.len() > MAX_MESSAGE {
        return Err(Error::ManifestTooLarge);
    }
    let manifest = serde_json::from_slice(data)?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_module(bytes: &[u8]) -> Result<()> {
    let types = wasmparser::validate(bytes)?;
    let exports = types.as_ref().core_exports().ok_or(Error::NotModule)?;
    let mut start = false;
    let mut memory = false;
    for export in exports {
        match export {
            ("_start", EntityType::Func(id)) => {
                let func = types[id].unwrap_func();
                start = func.params().is_empty() && func.results().is_empty();
            }
            ("memory", EntityType::Memory(_)) => memory = true,
            _ => {}
        }
    }
    if !start {
        return Err(Error::MissingEntryPoint);
    }
    if !memory {
        return Err(Error::MissingMemory);
    }
    Ok(())
}

pub fn extract(bytes: &[u8]) -> Result<Manifest> {
    let section = manifest_section(bytes)?.ok_or(Error::MissingManifest)?;
    validate_module(bytes)?;
    decode_manifest(section)
}

/// Append a custom section without modifying or executing the original module.
pub fn package(mut bytes: Vec<u8>, data: &[u8]) -> Result<(Vec<u8>, Manifest)> {
    let manifest = decode_manifest(data)?;
    if manifest_section(&bytes)?.is_some() {
        return Err(Error::AlreadyBuilt);
    }
    validate_module(&bytes)?;
    CustomSection {
        name: MANIFEST.into(),
        data: data.into(),
    }
    .append_to(&mut bytes);
    if bytes.len() > MAX_ARTIFACT {
        return Err(Error::ArtifactTooLarge);
    }
    Ok((bytes, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    // A valid command that traps if executed.
    const MODULE: &[u8] = b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x03\x02\x01\0\
        \x05\x03\x01\0\x01\x07\x13\x02\x06memory\x02\0\x06_start\0\0\x0a\x05\x01\x03\0\0\x0b";

    #[test]
    fn rejects_missing_wasi_exports() {
        for (export, expected) in [
            ("memory", Error::MissingMemory),
            ("_start", Error::MissingEntryPoint),
        ] {
            let mut raw = MODULE.to_vec();
            let index = raw
                .windows(export.len())
                .position(|name| name == export.as_bytes())
                .unwrap();
            raw[index] = b'x';
            assert_eq!(
                validate_module(&raw).unwrap_err().to_string(),
                expected.to_string()
            );
        }
    }

    #[test]
    fn package_embeds_one_manifest_and_digest_covers_it() -> Result<()> {
        let data = serde_json::json!({
            "protocol":"v0","name":"demo","version":"1.0.1","commands":[{"path":["list"]}],"about":"a".repeat(256)
        });
        let data = serde_json::to_vec(&data)?;
        let raw = MODULE.to_vec();
        assert!(matches!(extract(&raw), Err(Error::MissingManifest)));
        let (artifact, _) = package(raw.clone(), &data)?;
        assert!(artifact.starts_with(&raw));
        let manifest = extract(&artifact)?;
        assert_eq!(manifest.name, "demo");
        assert_eq!(manifest.about.len(), 256);
        assert_eq!(
            digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(digest(&raw), digest(&artifact));
        assert!(matches!(
            package(artifact.clone(), &data),
            Err(Error::AlreadyBuilt)
        ));
        let mut duplicate = artifact.clone();
        duplicate.extend_from_slice(&artifact[raw.len()..]);
        assert!(matches!(extract(&duplicate), Err(Error::DuplicateManifest)));
        let error = extract(&artifact[..artifact.len() - 1]).unwrap_err();
        assert_eq!(error.code(), PluginErrorCode::invalid_artifact);
        assert!(matches!(error, Error::Parse(_)));
        assert!(matches!(extract(b"invalid"), Err(Error::NotModule)));
        Ok(())
    }

    #[test]
    fn invalid_manifest_protocol_and_schema_are_rejected() {
        for data in [
            r#"{"protocol":"v1"}"#,
            r#"{"name":"missing-protocol"}"#,
            r#"{"protocol":"v0","resources":42}"#,
        ] {
            let error = package(MODULE.to_vec(), data.as_bytes()).unwrap_err();
            assert_eq!(error.code(), PluginErrorCode::invalid_manifest);
        }
    }
}
