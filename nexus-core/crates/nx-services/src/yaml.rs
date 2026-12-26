//! `yaml.safe_load` with PyYAML's rules: nx-config's reader, compiled into this crate because it is private there.

#[path = "../../nx-config/src/yaml.rs"]
mod shared;

pub(crate) use shared::safe_load;
