//! Клиенты REG.RU: CloudVPS (`api.cloudvps.reg.ru`) и REG.API v2 (`api.reg.ru/api/regru2`).

pub mod client;
pub mod credentials;
pub mod error;
pub mod spec;

pub use client::{
    DEFAULT_MAX_RESPONSE_BYTES, RegRuClient, SCRUBBED, encode_path_segment, is_plain_path,
};
pub use credentials::{
    CredentialError, CredentialStore, InMemoryStore, KEYRING_SERVICE, KeyringStore,
    RegRu2Credentials, RegRuCredentials, credentials_account,
};
pub use error::RegRuError;
pub use reqwest::Url;
pub use spec::{AccessLevel, Api, HttpMethod, OperationDef, ParamDef, ParamKind, ParamLocation};
