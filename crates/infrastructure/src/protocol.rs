//! Hand-written prost bindings for the subset of the Terraform plugin
//! protocol (tfplugin5 and tfplugin6) that cuenv drives.
//!
//! The upstream `.proto` files live in `hashicorp/terraform` under
//! `docs/plugin-protocol/`. Field tags below mirror those files exactly;
//! anything cuenv does not read is left out, which protobuf decoding
//! tolerates by skipping unknown fields.
//!
//! Protocols 5 and 6 are wire-identical for every managed-resource and
//! data-source RPC used here. They differ in RPC names (see [`crate::plugin`]) and in
//! `Schema.Attribute`, where tag 10 is `write_only` in protocol 5 but the
//! nested attribute type in protocol 6, so schema messages exist once per
//! protocol.
//!
//! The `required` attribute flag is not decoded: required is implied by
//! neither optional nor computed. The attribute flags added after
//! `sensitive` (`deprecated`, `write_only`) are decoded as `Option<bool>`:
//! absent and `false` mean the same. `write_only`, descriptions, deprecation and
//! nested block item bounds are decoded for the generated CUE types (see
//! [`crate::cue_types`]). Function schemas are not decoded. Of the provider's
//! `ServerCapabilities` only `plan_destroy` is decoded; it makes cuenv plan
//! every destroy.

use std::collections::HashMap;

/// Opaque encoding of a Terraform value. cuenv always sends MessagePack.
#[derive(Clone, PartialEq, prost::Message)]
pub struct DynamicValue {
    #[prost(bytes = "vec", tag = "1")]
    pub message_pack: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub json: Vec<u8>,
}

/// Diagnostic severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum Severity {
    Invalid = 0,
    Error = 1,
    Warning = 2,
}

/// A warning or error reported by a provider.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Diagnostic {
    #[prost(enumeration = "Severity", tag = "1")]
    pub severity: i32,
    #[prost(string, tag = "2")]
    pub summary: String,
    #[prost(string, tag = "3")]
    pub detail: String,
    #[prost(message, optional, tag = "4")]
    pub attribute: Option<AttributePath>,
}

/// Path to an attribute within a value.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AttributePath {
    #[prost(message, repeated, tag = "1")]
    pub steps: Vec<AttributePathStep>,
}

/// One step of an [`AttributePath`].
#[derive(Clone, PartialEq, prost::Message)]
pub struct AttributePathStep {
    #[prost(oneof = "Selector", tags = "1, 2, 3")]
    pub selector: Option<Selector>,
}

/// Selector of an [`AttributePathStep`].
#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Selector {
    #[prost(string, tag = "1")]
    AttributeName(String),
    #[prost(string, tag = "2")]
    ElementKeyString(String),
    #[prost(int64, tag = "3")]
    ElementKeyInt(i64),
}

/// Stored state handed to `UpgradeResourceState`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RawState {
    #[prost(bytes = "vec", tag = "1")]
    pub json: Vec<u8>,
    #[prost(map = "string, string", tag = "2")]
    pub flatmap: HashMap<String, String>,
}

/// Features the client (cuenv) supports.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientCapabilities {
    #[prost(bool, tag = "1")]
    pub deferral_allowed: bool,
    #[prost(bool, tag = "2")]
    pub write_only_attributes_allowed: bool,
}

/// Optional protocol features a provider supports, reported with its
/// schema (tag 6 of `GetProviderSchema.Response` in both protocols).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerCapabilities {
    /// The provider expects `PlanResourceChange` for every destroy.
    #[prost(bool, tag = "1")]
    pub plan_destroy: bool,
}

/// Nesting mode shared by nested blocks (protocols 5 and 6) and nested
/// attributes (protocol 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum NestingMode {
    Invalid = 0,
    Single = 1,
    List = 2,
    Set = 3,
    Map = 4,
    Group = 5,
}

/// Empty request message (`GetProviderSchema`, `StopProvider`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct Empty {}

/// `StopProvider.Response` / `Stop.Response`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct StopResponse {
    #[prost(string, tag = "1")]
    pub error: String,
}

/// `ValidateProviderConfig.Request` (protocol 6) / `PrepareProviderConfig.Request` (protocol 5).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ValidateProviderConfigurationRequest {
    #[prost(message, optional, tag = "1")]
    pub configuration: Option<DynamicValue>,
}

/// `ValidateProviderConfig.Response` (protocol 6) / `PrepareProviderConfig.Response` (protocol 5).
///
/// Protocol 5 additionally returns `prepared_config` at tag 1, which cuenv ignores.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ValidateProviderConfigurationResponse {
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
}

/// `ConfigureProvider.Request` (protocol 6) / `Configure.Request` (protocol 5).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ConfigureProviderRequest {
    #[prost(string, tag = "1")]
    pub terraform_version: String,
    #[prost(message, optional, tag = "2")]
    pub configuration: Option<DynamicValue>,
    #[prost(message, optional, tag = "3")]
    pub client_capabilities: Option<ClientCapabilities>,
}

/// Response carrying only diagnostics at tag 1.
#[derive(Clone, PartialEq, prost::Message)]
pub struct DiagnosticsResponse {
    #[prost(message, repeated, tag = "1")]
    pub diagnostics: Vec<Diagnostic>,
}

/// `ValidateResourceConfig.Request` (protocol 6) / `ValidateResourceTypeConfig.Request` (protocol 5).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ValidateResourceConfigurationRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub configuration: Option<DynamicValue>,
    #[prost(message, optional, tag = "3")]
    pub client_capabilities: Option<ClientCapabilities>,
}

/// `ValidateDataResourceConfig.Request` (protocol 6) / `ValidateDataSourceConfig.Request` (protocol 5).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ValidateDataSourceConfigurationRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub configuration: Option<DynamicValue>,
}

/// `ReadDataSource.Request`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ReadDataSourceRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub configuration: Option<DynamicValue>,
    #[prost(message, optional, tag = "4")]
    pub client_capabilities: Option<ClientCapabilities>,
}

/// `ReadDataSource.Response`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ReadDataSourceResponse {
    #[prost(message, optional, tag = "1")]
    pub state: Option<DynamicValue>,
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(message, optional, tag = "3")]
    pub deferred: Option<Deferred>,
}

/// `google.protobuf.Timestamp`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Timestamp {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}

/// `ValidateEphemeralResourceConfig.Request`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ValidateEphemeralResourceConfigurationRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub configuration: Option<DynamicValue>,
}

/// `OpenEphemeralResource.Request`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct OpenEphemeralResourceRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub configuration: Option<DynamicValue>,
    #[prost(message, optional, tag = "3")]
    pub client_capabilities: Option<ClientCapabilities>,
}

/// `OpenEphemeralResource.Response`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct OpenEphemeralResourceResponse {
    #[prost(message, repeated, tag = "1")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(message, optional, tag = "2")]
    pub renew_at: Option<Timestamp>,
    #[prost(message, optional, tag = "3")]
    pub result: Option<DynamicValue>,
    #[prost(bytes = "vec", optional, tag = "4")]
    pub private: Option<Vec<u8>>,
    #[prost(message, optional, tag = "5")]
    pub deferred: Option<Deferred>,
}

/// `RenewEphemeralResource.Request`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RenewEphemeralResourceRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub private: Option<Vec<u8>>,
}

/// `RenewEphemeralResource.Response`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RenewEphemeralResourceResponse {
    #[prost(message, repeated, tag = "1")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(message, optional, tag = "2")]
    pub renew_at: Option<Timestamp>,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub private: Option<Vec<u8>>,
}

/// `CloseEphemeralResource.Request`, shared by protocols 5 and 6. Its response
/// carries only diagnostics, as [`DiagnosticsResponse`].
#[derive(Clone, PartialEq, prost::Message)]
pub struct CloseEphemeralResourceRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub private: Option<Vec<u8>>,
}

/// `UpgradeResourceState.Request`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct UpgradeResourceStateRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(int64, tag = "2")]
    pub version: i64,
    #[prost(message, optional, tag = "3")]
    pub raw_state: Option<RawState>,
}

/// `UpgradeResourceState.Response`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct UpgradeResourceStateResponse {
    #[prost(message, optional, tag = "1")]
    pub upgraded_state: Option<DynamicValue>,
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
}

/// `ReadResource.Request`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ReadResourceRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub current_state: Option<DynamicValue>,
    #[prost(bytes = "vec", tag = "3")]
    pub private: Vec<u8>,
    #[prost(message, optional, tag = "5")]
    pub client_capabilities: Option<ClientCapabilities>,
    #[prost(message, optional, tag = "6")]
    pub current_identity: Option<ResourceIdentityData>,
}

/// `Deferred`: the provider could not act yet and asks the client to retry
/// later. cuenv advertises no deferral support, so any deferral is an error.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Deferred {
    #[prost(int32, tag = "1")]
    pub reason: i32,
}

/// `ReadResource.Response`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ReadResourceResponse {
    #[prost(message, optional, tag = "1")]
    pub new_state: Option<DynamicValue>,
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(bytes = "vec", tag = "3")]
    pub private: Vec<u8>,
    #[prost(message, optional, tag = "4")]
    pub deferred: Option<Deferred>,
    #[prost(message, optional, tag = "5")]
    pub new_identity: Option<ResourceIdentityData>,
}

/// Identity returned by a provider, encoded against its separate identity
/// schema. Decoded so unsupported identity data cannot be silently discarded.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ResourceIdentityData {
    #[prost(message, optional, tag = "1")]
    pub identity_data: Option<DynamicValue>,
}

/// String-identifier `ImportResourceState.Request`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ImportResourceStateRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(string, tag = "2")]
    pub identifier: String,
    #[prost(message, optional, tag = "3")]
    pub client_capabilities: Option<ClientCapabilities>,
}

/// One provider result from `ImportResourceState`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ImportedResource {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub state: Option<DynamicValue>,
    #[prost(bytes = "vec", tag = "3")]
    pub private: Vec<u8>,
    #[prost(message, optional, tag = "4")]
    pub identity: Option<ResourceIdentityData>,
}

/// `ImportResourceState.Response`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ImportResourceStateResponse {
    #[prost(message, repeated, tag = "1")]
    pub imported_resources: Vec<ImportedResource>,
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(message, optional, tag = "3")]
    pub deferred: Option<Deferred>,
}

/// `PlanResourceChange.Request`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct PlanResourceChangeRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub prior_state: Option<DynamicValue>,
    #[prost(message, optional, tag = "3")]
    pub proposed_new_state: Option<DynamicValue>,
    #[prost(message, optional, tag = "4")]
    pub configuration: Option<DynamicValue>,
    #[prost(bytes = "vec", tag = "5")]
    pub prior_private: Vec<u8>,
    #[prost(message, optional, tag = "7")]
    pub client_capabilities: Option<ClientCapabilities>,
    #[prost(message, optional, tag = "8")]
    pub prior_identity: Option<ResourceIdentityData>,
}

/// `PlanResourceChange.Response`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct PlanResourceChangeResponse {
    #[prost(message, optional, tag = "1")]
    pub planned_state: Option<DynamicValue>,
    #[prost(message, repeated, tag = "2")]
    pub requires_replace: Vec<AttributePath>,
    #[prost(bytes = "vec", tag = "3")]
    pub planned_private: Vec<u8>,
    #[prost(message, repeated, tag = "4")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(bool, tag = "5")]
    pub legacy_type_system: bool,
    #[prost(message, optional, tag = "6")]
    pub deferred: Option<Deferred>,
    #[prost(message, optional, tag = "7")]
    pub planned_identity: Option<ResourceIdentityData>,
}

/// `ApplyResourceChange.Request`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ApplyResourceChangeRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(message, optional, tag = "2")]
    pub prior_state: Option<DynamicValue>,
    #[prost(message, optional, tag = "3")]
    pub planned_state: Option<DynamicValue>,
    #[prost(message, optional, tag = "4")]
    pub configuration: Option<DynamicValue>,
    #[prost(bytes = "vec", tag = "5")]
    pub planned_private: Vec<u8>,
    #[prost(message, optional, tag = "7")]
    pub planned_identity: Option<ResourceIdentityData>,
}

/// `ApplyResourceChange.Response`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ApplyResourceChangeResponse {
    #[prost(message, optional, tag = "1")]
    pub new_state: Option<DynamicValue>,
    #[prost(bytes = "vec", tag = "2")]
    pub private: Vec<u8>,
    #[prost(message, repeated, tag = "3")]
    pub diagnostics: Vec<Diagnostic>,
    #[prost(bool, tag = "4")]
    pub legacy_type_system: bool,
    #[prost(message, optional, tag = "5")]
    pub new_identity: Option<ResourceIdentityData>,
}

/// `ResourceIdentitySchema.IdentityAttribute`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct IdentityAttribute {
    #[prost(string, tag = "1")]
    pub name: String,
    /// The attribute's cty type, as JSON.
    #[prost(bytes = "vec", tag = "2")]
    pub r#type: Vec<u8>,
    #[prost(bool, tag = "3")]
    pub required_for_import: bool,
    #[prost(bool, tag = "4")]
    pub optional_for_import: bool,
    #[prost(string, tag = "5")]
    pub description: String,
}

/// `ResourceIdentitySchema`: a resource type's versioned identity object.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ResourceIdentitySchema {
    #[prost(int64, tag = "1")]
    pub version: i64,
    #[prost(message, repeated, tag = "2")]
    pub identity_attributes: Vec<IdentityAttribute>,
}

/// `GetResourceIdentitySchemas.Response`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct GetResourceIdentitySchemasResponse {
    #[prost(map = "string, message", tag = "1")]
    pub identity_schemas: HashMap<String, ResourceIdentitySchema>,
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
}

/// `UpgradeResourceIdentity.Request`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct UpgradeResourceIdentityRequest {
    #[prost(string, tag = "1")]
    pub type_name: String,
    #[prost(int64, tag = "2")]
    pub version: i64,
    #[prost(message, optional, tag = "3")]
    pub raw_identity: Option<RawState>,
}

/// `UpgradeResourceIdentity.Response`, shared by protocols 5 and 6.
#[derive(Clone, PartialEq, prost::Message)]
pub struct UpgradeResourceIdentityResponse {
    #[prost(message, optional, tag = "1")]
    pub upgraded_identity: Option<ResourceIdentityData>,
    #[prost(message, repeated, tag = "2")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Schema messages for protocol 6.
pub mod version6 {
    use super::{Diagnostic, NestingMode, ServerCapabilities};
    use std::collections::HashMap;

    /// `GetProviderSchema.Response`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GetProviderSchemaResponse {
        #[prost(message, optional, tag = "1")]
        pub provider: Option<Schema>,
        #[prost(map = "string, message", tag = "2")]
        pub resource_schemas: HashMap<String, Schema>,
        #[prost(map = "string, message", tag = "3")]
        pub data_source_schemas: HashMap<String, Schema>,
        #[prost(map = "string, message", tag = "8")]
        pub ephemeral_resource_schemas: HashMap<String, Schema>,
        #[prost(message, repeated, tag = "4")]
        pub diagnostics: Vec<Diagnostic>,
        #[prost(message, optional, tag = "6")]
        pub server_capabilities: Option<ServerCapabilities>,
    }

    /// `Schema`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Schema {
        #[prost(int64, tag = "1")]
        pub version: i64,
        #[prost(message, optional, tag = "2")]
        pub block: Option<Block>,
    }

    /// `Schema.Block`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Block {
        #[prost(message, repeated, tag = "2")]
        pub attributes: Vec<Attribute>,
        #[prost(message, repeated, tag = "3")]
        pub nested_blocks: Vec<NestedBlock>,
        #[prost(string, tag = "4")]
        pub description: String,
        #[prost(bool, tag = "6")]
        pub deprecated: bool,
        #[prost(string, tag = "7")]
        pub deprecation_message: String,
    }

    /// `Schema.Attribute`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Attribute {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(bytes = "vec", tag = "2")]
        pub r#type: Vec<u8>,
        #[prost(message, optional, tag = "10")]
        pub nested_type: Option<Object>,
        #[prost(bool, tag = "5")]
        pub optional: bool,
        #[prost(bool, tag = "6")]
        pub computed: bool,
        #[prost(bool, tag = "7")]
        pub sensitive: bool,
        #[prost(string, tag = "3")]
        pub description: String,
        #[prost(bool, optional, tag = "9")]
        pub deprecated: Option<bool>,
        #[prost(bool, optional, tag = "11")]
        pub write_only: Option<bool>,
        #[prost(string, tag = "12")]
        pub deprecation_message: String,
    }

    /// `Schema.NestedBlock`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct NestedBlock {
        #[prost(string, tag = "1")]
        pub type_name: String,
        #[prost(message, optional, tag = "2")]
        pub block: Option<Block>,
        #[prost(enumeration = "NestingMode", tag = "3")]
        pub nesting: i32,
        #[prost(int64, tag = "4")]
        pub min_items: i64,
        #[prost(int64, tag = "5")]
        pub max_items: i64,
    }

    /// `Schema.Object` (nested attribute type).
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Object {
        #[prost(message, repeated, tag = "1")]
        pub attributes: Vec<Attribute>,
        #[prost(enumeration = "NestingMode", tag = "3")]
        pub nesting: i32,
    }
}

/// Schema messages for protocol 5.
pub mod version5 {
    use super::{Diagnostic, NestingMode, ServerCapabilities};
    use std::collections::HashMap;

    /// `GetProviderSchema.Response`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GetProviderSchemaResponse {
        #[prost(message, optional, tag = "1")]
        pub provider: Option<Schema>,
        #[prost(map = "string, message", tag = "2")]
        pub resource_schemas: HashMap<String, Schema>,
        #[prost(map = "string, message", tag = "3")]
        pub data_source_schemas: HashMap<String, Schema>,
        #[prost(map = "string, message", tag = "8")]
        pub ephemeral_resource_schemas: HashMap<String, Schema>,
        #[prost(message, repeated, tag = "4")]
        pub diagnostics: Vec<Diagnostic>,
        #[prost(message, optional, tag = "6")]
        pub server_capabilities: Option<ServerCapabilities>,
    }

    /// `Schema`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Schema {
        #[prost(int64, tag = "1")]
        pub version: i64,
        #[prost(message, optional, tag = "2")]
        pub block: Option<Block>,
    }

    /// `Schema.Block`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Block {
        #[prost(message, repeated, tag = "2")]
        pub attributes: Vec<Attribute>,
        #[prost(message, repeated, tag = "3")]
        pub nested_blocks: Vec<NestedBlock>,
        #[prost(string, tag = "4")]
        pub description: String,
        #[prost(bool, tag = "6")]
        pub deprecated: bool,
        #[prost(string, tag = "7")]
        pub deprecation_message: String,
    }

    /// `Schema.Attribute`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Attribute {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(bytes = "vec", tag = "2")]
        pub r#type: Vec<u8>,
        #[prost(bool, tag = "5")]
        pub optional: bool,
        #[prost(bool, tag = "6")]
        pub computed: bool,
        #[prost(bool, tag = "7")]
        pub sensitive: bool,
        #[prost(string, tag = "3")]
        pub description: String,
        #[prost(bool, optional, tag = "9")]
        pub deprecated: Option<bool>,
        #[prost(bool, optional, tag = "10")]
        pub write_only: Option<bool>,
        #[prost(string, tag = "11")]
        pub deprecation_message: String,
    }

    /// `Schema.NestedBlock`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct NestedBlock {
        #[prost(string, tag = "1")]
        pub type_name: String,
        #[prost(message, optional, tag = "2")]
        pub block: Option<Block>,
        #[prost(enumeration = "NestingMode", tag = "3")]
        pub nesting: i32,
        #[prost(int64, tag = "4")]
        pub min_items: i64,
        #[prost(int64, tag = "5")]
        pub max_items: i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn ephemeral_messages_match_the_wire_contract() -> std::result::Result<(), prost::DecodeError> {
        // Independent upstream wire fixture, protocols 5 and 6 alike: Open.Response
        // with a warning-free result (3), private bytes (4) and renew_at (2: 5s).
        let response = OpenEphemeralResourceResponse::decode(
            b"\x12\x02\x08\x05\x1a\x03\x0a\x01\x80\x22\x02ab".as_slice(),
        )?;
        assert_eq!(
            response.renew_at,
            Some(Timestamp {
                seconds: 5,
                nanos: 0
            })
        );
        assert_eq!(response.private.as_deref(), Some(b"ab".as_slice()));
        assert_eq!(
            response.result.map(|value| value.message_pack),
            Some(vec![0x80])
        );
        assert!(response.deferred.is_none());
        // An absent `optional bytes` field is distinct from an empty one.
        let empty = OpenEphemeralResourceResponse::decode(b"\x22\x00".as_slice())?;
        assert_eq!(empty.private, Some(Vec::new()));
        assert_eq!(
            OpenEphemeralResourceResponse::decode(b"".as_slice())?.private,
            None
        );
        let renew = RenewEphemeralResourceRequest {
            type_name: "t".into(),
            private: Some(b"ab".to_vec()),
        };
        assert_eq!(renew.encode_to_vec(), b"\x0a\x01t\x12\x02ab");
        let close = CloseEphemeralResourceRequest {
            type_name: "t".into(),
            private: None,
        };
        assert_eq!(close.encode_to_vec(), b"\x0a\x01t");
        let open = OpenEphemeralResourceRequest {
            type_name: "t".into(),
            configuration: Some(DynamicValue {
                message_pack: vec![0x80],
                json: Vec::new(),
            }),
            client_capabilities: Some(ClientCapabilities::default()),
        };
        assert_eq!(
            open.encode_to_vec(),
            b"\x0a\x01t\x12\x03\x0a\x01\x80\x1a\x00"
        );
        Ok(())
    }

    #[test]
    fn data_source_requests_match_both_protocols_wire_contract() {
        let configuration = Some(DynamicValue {
            message_pack: vec![0x80],
            json: Vec::new(),
        });
        let validation = ValidateDataSourceConfigurationRequest {
            type_name: "t".to_string(),
            configuration: configuration.clone(),
        };
        // Validation has only type_name (1) and config (2), unlike resources.
        assert_eq!(validation.encode_to_vec(), b"\x0a\x01t\x12\x03\x0a\x01\x80");
        let read = ReadDataSourceRequest {
            type_name: "t".to_string(),
            configuration,
            client_capabilities: Some(ClientCapabilities::default()),
        };
        // Tag 3 is provider_meta, which cuenv does not send. Capabilities are
        // tag 4, with both deferral and write-only support disabled.
        assert_eq!(
            read.encode_to_vec(),
            b"\x0a\x01t\x12\x03\x0a\x01\x80\x22\x00"
        );
    }

    #[test]
    fn data_source_response_preserves_state_diagnostics_and_deferral()
    -> Result<(), prost::DecodeError> {
        // Upstream tags: state (1), diagnostics (2), deferred (3).
        let response = ReadDataSourceResponse::decode(
            b"\x0a\x04\x12\x02{}\x12\x05\x08\x02\x12\x01w\x1a\x02\x08\x01".as_slice(),
        )?;
        assert_eq!(
            response.state.as_ref().map(|state| state.json.as_slice()),
            Some(b"{}".as_slice())
        );
        assert_eq!(response.diagnostics.len(), 1);
        assert_eq!(response.diagnostics[0].severity, Severity::Warning as i32);
        assert_eq!(response.diagnostics[0].summary, "w");
        assert_eq!(response.deferred.map(|deferred| deferred.reason), Some(1));
        // Even an empty Deferred message must survive so the engine rejects it.
        let empty_deferral = ReadDataSourceResponse::decode(b"\x1a\x00".as_slice())?;
        assert!(empty_deferral.deferred.is_some());
        let immediate = ReadDataSourceResponse::decode(b"\x0a\x03\x0a\x01\x80".as_slice())?;
        assert_eq!(
            immediate.state.map(|state| state.message_pack),
            Some(vec![0x80])
        );
        assert!(immediate.deferred.is_none());
        Ok(())
    }

    #[test]
    fn import_response_decodes_provider_data_and_unsupported_features()
    -> Result<(), prost::DecodeError> {
        // Wire fixture shared by protocols 5 and 6, built from the upstream
        // field numbers rather than round-tripping our own message definitions.
        let bytes = b"\x0a\x14\x0a\x01t\x12\x04\x12\x02{}\x1a\x01p\x22\x06\x0a\x04\x12\x02{}\x12\x05\x08\x02\x12\x01w\x1a\x02\x08\x01";
        let response = ImportResourceStateResponse::decode(bytes.as_slice())?;
        assert_eq!(response.imported_resources.len(), 1);
        let imported = &response.imported_resources[0];
        assert_eq!(imported.type_name, "t");
        assert_eq!(imported.private, b"p");
        assert_eq!(
            imported.state.as_ref().map(|state| state.json.as_slice()),
            Some(b"{}".as_slice())
        );
        assert_eq!(
            imported
                .identity
                .as_ref()
                .and_then(|identity| identity.identity_data.as_ref())
                .map(|data| data.json.as_slice()),
            Some(b"{}".as_slice())
        );
        assert_eq!(response.diagnostics.len(), 1);
        assert_eq!(response.diagnostics[0].severity, Severity::Warning as i32);
        assert_eq!(response.diagnostics[0].summary, "w");
        assert_eq!(response.deferred.map(|deferred| deferred.reason), Some(1));
        Ok(())
    }

    #[test]
    fn refresh_identity_is_not_silently_discarded() -> Result<(), prost::DecodeError> {
        let response = ReadResourceResponse::decode(b"\x2a\x06\x0a\x04\x12\x02{}".as_slice())?;
        assert!(response.new_identity.is_some());
        Ok(())
    }

    #[test]
    fn identity_fields_use_the_upstream_tags() -> Result<(), prost::DecodeError> {
        let identity = || {
            Some(ResourceIdentityData {
                identity_data: Some(DynamicValue {
                    message_pack: vec![0x80],
                    json: Vec::new(),
                }),
            })
        };
        // ReadResource.current_identity is 6, PlanResourceChange.prior_identity
        // 8, ApplyResourceChange.planned_identity 7 (protocols 5.9 and 6.9).
        let read = ReadResourceRequest {
            current_identity: identity(),
            ..ReadResourceRequest::default()
        };
        assert_eq!(read.encode_to_vec(), b"\x32\x05\x0a\x03\x0a\x01\x80");
        let plan = PlanResourceChangeRequest {
            prior_identity: identity(),
            ..PlanResourceChangeRequest::default()
        };
        assert_eq!(plan.encode_to_vec(), b"\x42\x05\x0a\x03\x0a\x01\x80");
        let apply = ApplyResourceChangeRequest {
            planned_identity: identity(),
            ..ApplyResourceChangeRequest::default()
        };
        assert_eq!(apply.encode_to_vec(), b"\x3a\x05\x0a\x03\x0a\x01\x80");
        // Responses: planned_identity 7, new_identity 5.
        let planned =
            PlanResourceChangeResponse::decode(b"\x3a\x05\x0a\x03\x0a\x01\x80".as_slice())?;
        assert_eq!(planned.planned_identity, identity());
        let applied =
            ApplyResourceChangeResponse::decode(b"\x2a\x05\x0a\x03\x0a\x01\x80".as_slice())?;
        assert_eq!(applied.new_identity, identity());
        // GetResourceIdentitySchemas: map entry (1) of name and schema
        // (version 1, one attribute named "id" of type "string").
        let schemas = GetResourceIdentitySchemasResponse::decode(
            b"\x0a\x1b\x0a\x01t\x12\x16\x08\x01\x12\x12\x0a\x02id\x12\x08\"string\"\x18\x01 \x00"
                .as_slice(),
        )?;
        let schema = &schemas.identity_schemas["t"];
        assert_eq!(schema.version, 1);
        assert_eq!(schema.identity_attributes[0].name, "id");
        assert_eq!(schema.identity_attributes[0].r#type, b"\"string\"");
        assert!(schema.identity_attributes[0].required_for_import);
        Ok(())
    }
}
