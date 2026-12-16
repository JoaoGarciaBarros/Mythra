//! Sistema de plugins externos do Mythra.
//!
//! * [`manifest`] — modelo declarativo JSON (`PluginManifest`, endpoints,
//!   extratores `json_path`/`html_css`) e validação de schema.
//! * [`runtime`] — [`DynamicPluginProvider`], que interpreta o manifesto e
//!   implementa `MetadataProvider`, `VideoProvider` e `ReadingProvider`.
//! * [`manager`] — [`PluginManager`], persistência em `./plugins/*.json`,
//!   ativação/desativação e registro dinâmico no `ProviderRegistry`.

pub mod manager;
pub mod manifest;
pub mod runtime;

pub use manager::{
    AddMirrorInput, InstalledPluginInfo, MirrorValidationReport, PluginDiagnosis,
    PluginDiagnosticStep, PluginManager, UpdateMirrorInput,
};
pub use manifest::{
    AttributeRule, EndpointConfig, EndpointSpec, ExtractorRule, FallbackEndpointSpec, HttpMethod,
    MirrorConfig, MirrorMode, PluginAction, PluginCapability, PluginManifest, SingleEndpointSpec,
    ValidationStatus,
};
pub use runtime::DynamicPluginProvider;
