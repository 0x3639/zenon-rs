//! Protobuf wire definitions matching `common/types/protobuf.proto` tag-for-tag.

/// Mirrors `message AddressProto { bytes address = 1; }`.
#[derive(Clone, PartialEq, Eq, ::prost::Message)]
pub struct AddressProto {
    #[prost(bytes = "vec", tag = "1")]
    pub address: Vec<u8>,
}

/// Mirrors `message HashProto { bytes hash = 1; }`.
#[derive(Clone, PartialEq, Eq, ::prost::Message)]
pub struct HashProto {
    #[prost(bytes = "vec", tag = "1")]
    pub hash: Vec<u8>,
}

/// Mirrors `message HashHeightProto { HashProto hash = 1; uint64 height = 2; }`.
#[derive(Clone, PartialEq, Eq, ::prost::Message)]
pub struct HashHeightProto {
    #[prost(message, optional, tag = "1")]
    pub hash: Option<HashProto>,
    #[prost(uint64, tag = "2")]
    pub height: u64,
}

/// Mirrors `message AccountHeaderProto { AddressProto address = 1; HashHeightProto hashHeight = 2; }`.
#[derive(Clone, PartialEq, Eq, ::prost::Message)]
pub struct AccountHeaderProto {
    #[prost(message, optional, tag = "1")]
    pub address: Option<AddressProto>,
    #[prost(message, optional, tag = "2")]
    pub hash_height: Option<HashHeightProto>,
}
