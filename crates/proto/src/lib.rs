//! The Radiance Flow contract (`proto/radiance/flow/v1`): message types, gRPC clients and servers, and proto3 JSON
//! (serde) for the Connect endpoints PHP uses.
#![allow(clippy::pedantic, clippy::all, missing_docs)]

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/radiance.flow.v1.rs"));
    include!(concat!(env!("OUT_DIR"), "/radiance.flow.v1.serde.rs"));
}

/// The encoded `FileDescriptorSet`, for reflection and for the Connect router's method table.
pub const DESCRIPTOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/flow_descriptor.bin"));

pub use v1::*;

pub mod artifact_wire;
pub mod quality_wire;
