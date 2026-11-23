//! Tests for the ActionScript VM: the C++ class tests ported, and hand-assembled bytecode.
//!
//! The bytecode of the class tests is copied from tests/aurora/actionscript.cpp. The rest is
//! assembled with the helpers below, from the opcode semantics in src/aurora/actionscript/asbuffer.cpp.

#![allow(non_upper_case_globals, dead_code)]

use std::cell::RefCell;
use std::rc::Rc;

use flash::avm::{
    Bytecode, ClipId, ClipProperty, Error, HostValue, MovieHost, NullHost, ObjectId, Value, Vm,
};

const kTestClass: &[u8] = &[
    0x88, 0x37, 0x00, 0x08, 0x00, 0x54, 0x65, 0x73, 0x74, 0x00, 0x5f, 0x67, 0x6c, 0x6f, 0x62, 0x61,
    0x6c, 0x00, 0x69, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x74, 0x79, 0x70, 0x65, 0x00, 0x69, 0x6e,
    0x63, 0x00, 0x64, 0x65, 0x63, 0x00, 0x67, 0x65, 0x74, 0x49, 0x00, 0x41, 0x53, 0x53, 0x65, 0x74,
    0x50, 0x72, 0x6f, 0x70, 0x46, 0x6c, 0x61, 0x67, 0x73, 0x00, 0x96, 0x02, 0x00, 0x08, 0x00, 0x1c,
    0x12, 0x12, 0x9d, 0x02, 0x00, 0xb7, 0x00, 0x96, 0x02, 0x00, 0x08, 0x01, 0x1c, 0x96, 0x02, 0x00,
    0x08, 0x00, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x0d, 0x00, 0x96, 0x09, 0x00,
    0x04, 0x01, 0x08, 0x02, 0x07, 0x01, 0x00, 0x00, 0x00, 0x4f, 0x87, 0x01, 0x00, 0x00, 0x4f, 0x96,
    0x04, 0x00, 0x04, 0x00, 0x08, 0x03, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17, 0x96, 0x04, 0x00, 0x04,
    0x01, 0x08, 0x04, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x16, 0x00, 0x96, 0x08,
    0x00, 0x04, 0x01, 0x08, 0x02, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01, 0x00,
    0x00, 0x00, 0x47, 0x4f, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x05, 0x8e, 0x08, 0x00, 0x00,
    0x00, 0x00, 0x02, 0x29, 0x00, 0x16, 0x00, 0x96, 0x08, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04, 0x01,
    0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x0b, 0x4f, 0x4f, 0x96, 0x04,
    0x00, 0x04, 0x01, 0x08, 0x06, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x09, 0x00,
    0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x3e, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00,
    0x00, 0x00, 0x02, 0x04, 0x01, 0x07, 0x03, 0x00, 0x00, 0x00, 0x08, 0x07, 0x3d, 0x17, 0x00,
];
const kTestClass2a: &[u8] = &[
    0x88, 0x39, 0x00, 0x08, 0x00, 0x54, 0x65, 0x73, 0x74, 0x32, 0x5f, 0x61, 0x00, 0x5f, 0x67, 0x6c,
    0x6f, 0x62, 0x61, 0x6c, 0x00, 0x61, 0x00, 0x62, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x74, 0x79,
    0x70, 0x65, 0x00, 0x67, 0x65, 0x74, 0x41, 0x00, 0x67, 0x65, 0x74, 0x42, 0x00, 0x41, 0x53, 0x53,
    0x65, 0x74, 0x50, 0x72, 0x6f, 0x70, 0x46, 0x6c, 0x61, 0x67, 0x73, 0x00, 0x96, 0x02, 0x00, 0x08,
    0x00, 0x1c, 0x12, 0x12, 0x9d, 0x02, 0x00, 0x8e, 0x00, 0x96, 0x02, 0x00, 0x08, 0x01, 0x1c, 0x96,
    0x02, 0x00, 0x08, 0x00, 0x8e, 0x0e, 0x00, 0x00, 0x02, 0x00, 0x04, 0x29, 0x00, 0x02, 0x61, 0x00,
    0x03, 0x62, 0x00, 0x14, 0x00, 0x96, 0x06, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04, 0x02, 0x4f, 0x96,
    0x06, 0x00, 0x04, 0x01, 0x08, 0x03, 0x04, 0x03, 0x4f, 0x87, 0x01, 0x00, 0x00, 0x4f, 0x96, 0x04,
    0x00, 0x04, 0x00, 0x08, 0x04, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17, 0x96, 0x04, 0x00, 0x04, 0x01,
    0x08, 0x05, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x09, 0x00, 0x96, 0x04, 0x00,
    0x04, 0x01, 0x08, 0x02, 0x4e, 0x3e, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x06, 0x8e, 0x08,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x09, 0x00, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x03,
    0x4e, 0x3e, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x02, 0x04, 0x01, 0x07, 0x03,
    0x00, 0x00, 0x00, 0x08, 0x07, 0x3d, 0x17, 0x00,
];
const kTestClass2b: &[u8] = &[
    0x88, 0x44, 0x00, 0x09, 0x00, 0x54, 0x65, 0x73, 0x74, 0x32, 0x5f, 0x62, 0x00, 0x5f, 0x67, 0x6c,
    0x6f, 0x62, 0x61, 0x6c, 0x00, 0x54, 0x65, 0x73, 0x74, 0x32, 0x5f, 0x61, 0x00, 0x70, 0x72, 0x6f,
    0x74, 0x6f, 0x74, 0x79, 0x70, 0x65, 0x00, 0x41, 0x6e, 0x64, 0x00, 0x67, 0x65, 0x74, 0x41, 0x00,
    0x67, 0x65, 0x74, 0x42, 0x00, 0x4f, 0x72, 0x00, 0x41, 0x53, 0x53, 0x65, 0x74, 0x50, 0x72, 0x6f,
    0x70, 0x46, 0x6c, 0x61, 0x67, 0x73, 0x00, 0x96, 0x02, 0x00, 0x08, 0x00, 0x1c, 0x12, 0x12, 0x9d,
    0x02, 0x00, 0xc7, 0x00, 0x96, 0x02, 0x00, 0x08, 0x01, 0x1c, 0x96, 0x02, 0x00, 0x08, 0x00, 0x8e,
    0x0e, 0x00, 0x00, 0x02, 0x00, 0x05, 0x19, 0x00, 0x03, 0x61, 0x00, 0x04, 0x62, 0x00, 0x11, 0x00,
    0x96, 0x0c, 0x00, 0x04, 0x04, 0x04, 0x03, 0x07, 0x02, 0x00, 0x00, 0x00, 0x04, 0x02, 0x03, 0x52,
    0x17, 0x87, 0x01, 0x00, 0x00, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08, 0x02, 0x1c, 0x69, 0x96,
    0x04, 0x00, 0x04, 0x00, 0x08, 0x03, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17, 0x96, 0x04, 0x00, 0x04,
    0x01, 0x08, 0x04, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x23, 0x00, 0x96, 0x09,
    0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x08, 0x05, 0x52, 0x4c, 0x12, 0x9d, 0x02, 0x00,
    0x0e, 0x00, 0x17, 0x96, 0x09, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x08, 0x06, 0x52,
    0x3e, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x07, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02,
    0x29, 0x00, 0x22, 0x00, 0x96, 0x09, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x08, 0x05,
    0x52, 0x4c, 0x9d, 0x02, 0x00, 0x0e, 0x00, 0x17, 0x96, 0x09, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00,
    0x04, 0x01, 0x08, 0x06, 0x52, 0x3e, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x02,
    0x04, 0x01, 0x07, 0x03, 0x00, 0x00, 0x00, 0x08, 0x08, 0x3d, 0x17, 0x00,
];
const kArrayTestClass: &[u8] = &[
    0x88, 0x5e, 0x00, 0x0a, 0x00, 0x41, 0x72, 0x72, 0x61, 0x79, 0x54, 0x65, 0x73, 0x74, 0x00, 0x5f,
    0x67, 0x6c, 0x6f, 0x62, 0x61, 0x6c, 0x00, 0x61, 0x72, 0x72, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f,
    0x74, 0x79, 0x70, 0x65, 0x00, 0x70, 0x75, 0x73, 0x68, 0x54, 0x77, 0x6f, 0x56, 0x61, 0x6c, 0x75,
    0x65, 0x73, 0x00, 0x70, 0x75, 0x73, 0x68, 0x00, 0x70, 0x6f, 0x70, 0x56, 0x61, 0x6c, 0x75, 0x65,
    0x00, 0x70, 0x6f, 0x70, 0x00, 0x73, 0x65, 0x74, 0x46, 0x69, 0x72, 0x73, 0x74, 0x5a, 0x65, 0x72,
    0x6f, 0x00, 0x41, 0x53, 0x53, 0x65, 0x74, 0x50, 0x72, 0x6f, 0x70, 0x46, 0x6c, 0x61, 0x67, 0x73,
    0x00, 0x96, 0x02, 0x00, 0x08, 0x00, 0x1c, 0x12, 0x12, 0x9d, 0x02, 0x00, 0xf0, 0x00, 0x96, 0x02,
    0x00, 0x08, 0x01, 0x1c, 0x96, 0x02, 0x00, 0x08, 0x00, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02,
    0x29, 0x00, 0x1d, 0x00, 0x96, 0x18, 0x00, 0x04, 0x01, 0x08, 0x02, 0x07, 0x03, 0x00, 0x00, 0x00,
    0x07, 0x02, 0x00, 0x00, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x07, 0x03, 0x00, 0x00, 0x00, 0x42,
    0x4f, 0x87, 0x01, 0x00, 0x00, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08, 0x03, 0x4e, 0x87, 0x01,
    0x00, 0x01, 0x17, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x04, 0x8e, 0x10, 0x00, 0x00, 0x02, 0x00,
    0x04, 0x29, 0x00, 0x02, 0x76, 0x31, 0x00, 0x03, 0x76, 0x32, 0x00, 0x2c, 0x00, 0x96, 0x0b, 0x00,
    0x04, 0x02, 0x07, 0x01, 0x00, 0x00, 0x00, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x02, 0x00, 0x08,
    0x05, 0x52, 0x17, 0x96, 0x0b, 0x00, 0x04, 0x03, 0x07, 0x01, 0x00, 0x00, 0x00, 0x04, 0x01, 0x08,
    0x02, 0x4e, 0x96, 0x02, 0x00, 0x08, 0x05, 0x52, 0x17, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08,
    0x06, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x14, 0x00, 0x96, 0x09, 0x00, 0x07,
    0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x02, 0x00, 0x08, 0x07, 0x52, 0x3e,
    0x4f, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x08, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29,
    0x00, 0x16, 0x00, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x0a, 0x00, 0x07, 0x00,
    0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x4f, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00,
    0x00, 0x00, 0x02, 0x04, 0x01, 0x07, 0x03, 0x00, 0x00, 0x00, 0x08, 0x09, 0x3d, 0x17, 0x00,
];
const kAClass: &[u8] = &[
    0x88, 0x32, 0x00, 0x07, 0x00, 0x41, 0x00, 0x5f, 0x67, 0x6c, 0x6f, 0x62, 0x61, 0x6c, 0x00, 0x74,
    0x65, 0x73, 0x74, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x74, 0x79, 0x70, 0x65, 0x00, 0x69, 0x6e,
    0x63, 0x00, 0x64, 0x65, 0x63, 0x00, 0x41, 0x53, 0x53, 0x65, 0x74, 0x50, 0x72, 0x6f, 0x70, 0x46,
    0x6c, 0x61, 0x67, 0x73, 0x00, 0x96, 0x02, 0x00, 0x08, 0x00, 0x1c, 0x12, 0x12, 0x9d, 0x02, 0x00,
    0xb1, 0x00, 0x96, 0x02, 0x00, 0x08, 0x01, 0x1c, 0x96, 0x02, 0x00, 0x08, 0x00, 0x8e, 0x08, 0x00,
    0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x16, 0x00, 0x96, 0x08, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04,
    0x01, 0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x47, 0x4f, 0x87, 0x01,
    0x00, 0x00, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08, 0x03, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17,
    0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x04, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00,
    0x16, 0x00, 0x96, 0x08, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x05,
    0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x47, 0x4f, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x05,
    0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0x29, 0x00, 0x16, 0x00, 0x96, 0x08, 0x00, 0x04, 0x01,
    0x08, 0x02, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x0b,
    0x4f, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x02, 0x04, 0x01, 0x07, 0x03, 0x00,
    0x00, 0x00, 0x08, 0x06, 0x3d, 0x17, 0x96, 0x09, 0x00, 0x04, 0x01, 0x08, 0x02, 0x07, 0x00, 0x00,
    0x00, 0x00, 0x4f, 0x00,
];
const kBClass: &[u8] = &[
    0x88, 0x2c, 0x00, 0x06, 0x00, 0x42, 0x00, 0x5f, 0x67, 0x6c, 0x6f, 0x62, 0x61, 0x6c, 0x00, 0x74,
    0x65, 0x73, 0x74, 0x00, 0x41, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x74, 0x79, 0x70, 0x65, 0x00,
    0x41, 0x53, 0x53, 0x65, 0x74, 0x50, 0x72, 0x6f, 0x70, 0x46, 0x6c, 0x61, 0x67, 0x73, 0x00, 0x96,
    0x02, 0x00, 0x08, 0x00, 0x1c, 0x12, 0x12, 0x9d, 0x02, 0x00, 0x68, 0x00, 0x96, 0x02, 0x00, 0x08,
    0x01, 0x1c, 0x96, 0x02, 0x00, 0x08, 0x00, 0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x03, 0x19, 0x00,
    0x23, 0x00, 0x96, 0x08, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x04, 0x02, 0x03, 0x52, 0x17, 0x96,
    0x08, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04, 0x01, 0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01,
    0x00, 0x00, 0x00, 0x47, 0x4f, 0x87, 0x01, 0x00, 0x00, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08,
    0x03, 0x1c, 0x69, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08, 0x04, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17,
    0x96, 0x0f, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x02, 0x04, 0x01, 0x07, 0x03, 0x00, 0x00, 0x00,
    0x08, 0x05, 0x3d, 0x17, 0x00,
];
const kCClass: &[u8] = &[
    0x88, 0x35, 0x00, 0x08, 0x00, 0x43, 0x00, 0x5f, 0x67, 0x6c, 0x6f, 0x62, 0x61, 0x6c, 0x00, 0x74,
    0x65, 0x73, 0x74, 0x00, 0x42, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x74, 0x79, 0x70, 0x65, 0x00,
    0x69, 0x6e, 0x63, 0x32, 0x00, 0x69, 0x6e, 0x63, 0x00, 0x41, 0x53, 0x53, 0x65, 0x74, 0x50, 0x72,
    0x6f, 0x70, 0x46, 0x6c, 0x61, 0x67, 0x73, 0x00, 0x96, 0x02, 0x00, 0x08, 0x00, 0x1c, 0x12, 0x12,
    0x9d, 0x02, 0x00, 0x97, 0x00, 0x96, 0x02, 0x00, 0x08, 0x01, 0x1c, 0x96, 0x02, 0x00, 0x08, 0x00,
    0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x03, 0x19, 0x00, 0x23, 0x00, 0x96, 0x08, 0x00, 0x07, 0x00,
    0x00, 0x00, 0x00, 0x04, 0x02, 0x03, 0x52, 0x17, 0x96, 0x08, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04,
    0x01, 0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x47, 0x4f, 0x87, 0x01,
    0x00, 0x00, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08, 0x03, 0x1c, 0x69, 0x96, 0x04, 0x00, 0x04,
    0x00, 0x08, 0x04, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x05,
    0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x03, 0x19, 0x00, 0x1c, 0x00, 0x96, 0x09, 0x00, 0x07, 0x00,
    0x00, 0x00, 0x00, 0x04, 0x02, 0x08, 0x06, 0x52, 0x17, 0x96, 0x09, 0x00, 0x07, 0x00, 0x00, 0x00,
    0x00, 0x04, 0x02, 0x08, 0x06, 0x52, 0x17, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00,
    0x02, 0x04, 0x01, 0x07, 0x03, 0x00, 0x00, 0x00, 0x08, 0x07, 0x3d, 0x17, 0x00,
];
const kDClass: &[u8] = &[
    0x88, 0x35, 0x00, 0x08, 0x00, 0x44, 0x00, 0x5f, 0x67, 0x6c, 0x6f, 0x62, 0x61, 0x6c, 0x00, 0x74,
    0x65, 0x73, 0x74, 0x00, 0x43, 0x00, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x74, 0x79, 0x70, 0x65, 0x00,
    0x69, 0x6e, 0x63, 0x32, 0x00, 0x69, 0x6e, 0x63, 0x00, 0x41, 0x53, 0x53, 0x65, 0x74, 0x50, 0x72,
    0x6f, 0x70, 0x46, 0x6c, 0x61, 0x67, 0x73, 0x00, 0x96, 0x02, 0x00, 0x08, 0x00, 0x1c, 0x12, 0x12,
    0x9d, 0x02, 0x00, 0x89, 0x00, 0x96, 0x02, 0x00, 0x08, 0x01, 0x1c, 0x96, 0x02, 0x00, 0x08, 0x00,
    0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x03, 0x19, 0x00, 0x23, 0x00, 0x96, 0x08, 0x00, 0x07, 0x00,
    0x00, 0x00, 0x00, 0x04, 0x02, 0x03, 0x52, 0x17, 0x96, 0x08, 0x00, 0x04, 0x01, 0x08, 0x02, 0x04,
    0x01, 0x08, 0x02, 0x4e, 0x96, 0x05, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00, 0x47, 0x4f, 0x87, 0x01,
    0x00, 0x00, 0x4f, 0x96, 0x04, 0x00, 0x04, 0x00, 0x08, 0x03, 0x1c, 0x69, 0x96, 0x04, 0x00, 0x04,
    0x00, 0x08, 0x04, 0x4e, 0x87, 0x01, 0x00, 0x01, 0x17, 0x96, 0x04, 0x00, 0x04, 0x01, 0x08, 0x05,
    0x8e, 0x08, 0x00, 0x00, 0x00, 0x00, 0x03, 0x19, 0x00, 0x0e, 0x00, 0x96, 0x09, 0x00, 0x07, 0x00,
    0x00, 0x00, 0x00, 0x04, 0x02, 0x08, 0x06, 0x52, 0x17, 0x4f, 0x96, 0x0f, 0x00, 0x07, 0x01, 0x00,
    0x00, 0x00, 0x02, 0x04, 0x01, 0x07, 0x03, 0x00, 0x00, 0x00, 0x08, 0x07, 0x3d, 0x17, 0x00,
];

// --- The C++ class tests (tests/aurora/actionscript.cpp), ported ---

fn member_number(vm: &mut Vm, object: ObjectId, name: &str) -> f64 {
    let value = vm.get_member(object, name).expect("get");
    vm.to_number(&value).expect("number")
}

fn member_object(vm: &mut Vm, object: ObjectId, name: &str) -> ObjectId {
    vm.get_member(object, name)
        .expect("get")
        .as_object()
        .expect("object")
}

#[test]
fn test_class() {
    let mut vm = Vm::new(NullHost);
    vm.run(&Bytecode::new(kTestClass)).expect("run");

    assert!(vm.has_variable("Test"));
    let test = vm
        .get_variable("Test")
        .expect("get")
        .as_object()
        .expect("object");
    let proto = member_object(&mut vm, test, "prototype");
    for name in ["dec", "inc", "getI"] {
        assert!(vm.has_member(proto, name));
        assert!(vm
            .get_member(proto, name)
            .expect("get")
            .as_object()
            .is_some());
    }

    let obj = vm
        .create_object("Test", &[])
        .expect("new")
        .as_object()
        .expect("object");
    assert_eq!(member_number(&mut vm, obj, "i"), 1.0);
    vm.call_method(obj, "dec", &[]).expect("dec");
    assert_eq!(member_number(&mut vm, obj, "i"), 0.0);
    vm.call_method(obj, "inc", &[]).expect("inc");
    vm.call_method(obj, "inc", &[]).expect("inc");
    assert_eq!(member_number(&mut vm, obj, "i"), 2.0);
    let get = vm.call_method(obj, "getI", &[]).expect("getI");
    assert_eq!(vm.to_number(&get).expect("number"), 2.0);
}

#[test]
fn test_class2() {
    let mut vm = Vm::new(NullHost);
    vm.run(&Bytecode::new(kTestClass2a)).expect("run a");
    vm.run(&Bytecode::new(kTestClass2b)).expect("run b");

    assert!(vm.has_variable("Test2_a"));
    assert!(vm.has_variable("Test2_b"));
    let testa = vm
        .get_variable("Test2_a")
        .expect("get")
        .as_object()
        .expect("object");
    let testb = vm
        .get_variable("Test2_b")
        .expect("get")
        .as_object()
        .expect("object");
    assert!(vm.has_member(testa, "prototype"));
    assert!(vm.has_member(testb, "prototype"));

    let args = [Value::Boolean(true), Value::Boolean(false)];
    let test = vm
        .create_object("Test2_b", &args)
        .expect("new")
        .as_object()
        .expect("object");
    for name in ["a", "b", "And", "Or", "getA", "getB"] {
        assert!(vm.has_member(test, name), "missing {name}");
    }
    assert!(vm.get_member(test, "a").expect("get").to_boolean());
    assert!(!vm.get_member(test, "b").expect("get").to_boolean());
    let a = vm.call_method(test, "getA", &[]).expect("getA");
    assert!(a.to_boolean());
    let b = vm.call_method(test, "getB", &[]).expect("getB");
    assert!(!b.to_boolean());

    vm.call_method(test, "And", &[]).expect("And");
    assert!(!vm.return_value().to_boolean());
    vm.call_method(test, "Or", &[]).expect("Or");
    assert!(vm.return_value().to_boolean());
}

#[test]
fn array_test_class() {
    let mut vm = Vm::new(NullHost);
    vm.run(&Bytecode::new(kArrayTestClass)).expect("run");

    assert!(vm.has_variable("ArrayTest"));
    let class = vm
        .get_variable("ArrayTest")
        .expect("get")
        .as_object()
        .expect("object");
    assert!(vm.has_member(class, "prototype"));

    let test = vm
        .create_object("ArrayTest", &[])
        .expect("new")
        .as_object()
        .expect("object");
    for name in ["pushTwoValues", "popValue", "setFirstZero"] {
        assert!(vm
            .get_member(test, name)
            .expect("get")
            .as_object()
            .is_some());
    }

    let array = member_object(&mut vm, test, "arr");
    assert_eq!(member_number(&mut vm, array, "length"), 3.0);

    let v = vm.call_method(test, "popValue", &[]).expect("pop");
    assert_eq!(member_number(&mut vm, array, "length"), 2.0);
    assert_eq!(vm.to_number(&v).expect("number"), 3.0);

    let v = vm.call_method(test, "popValue", &[]).expect("pop");
    assert_eq!(member_number(&mut vm, array, "length"), 1.0);
    assert_eq!(vm.to_number(&v).expect("number"), 2.0);

    vm.call_method(
        test,
        "pushTwoValues",
        &[Value::from(10.0), Value::from(11.0)],
    )
    .expect("push");
    assert_eq!(member_number(&mut vm, array, "length"), 3.0);
    assert_eq!(member_number(&mut vm, array, "0"), 1.0);
    assert_eq!(member_number(&mut vm, array, "1"), 10.0);
    assert_eq!(member_number(&mut vm, array, "2"), 11.0);

    vm.call_method(test, "setFirstZero", &[])
        .expect("setFirstZero");
    assert_eq!(member_number(&mut vm, array, "0"), 0.0);
    assert_eq!(member_number(&mut vm, array, "1"), 10.0);
    assert_eq!(member_number(&mut vm, array, "2"), 11.0);

    vm.set_member(array, "2", Value::from(46.0)).expect("set");
    assert_eq!(member_number(&mut vm, array, "2"), 46.0);
}

#[test]
fn cascading_inheritance() {
    let mut vm = Vm::new(NullHost);
    for code in [kAClass, kBClass, kCClass, kDClass] {
        vm.run(&Bytecode::new(code)).expect("run");
    }
    for name in ["A", "B", "C", "D"] {
        assert!(vm.has_variable(name), "missing {name}");
    }

    let d = vm
        .create_object("D", &[])
        .expect("new")
        .as_object()
        .expect("object");
    for name in ["dec", "inc", "inc2"] {
        assert!(vm.has_member(d, name));
    }
    assert_eq!(member_number(&mut vm, d, "test"), 4.0);
    vm.call_method(d, "inc", &[]).expect("inc");
    assert_eq!(member_number(&mut vm, d, "test"), 5.0);
    vm.call_method(d, "inc2", &[]).expect("inc2");
    assert_eq!(member_number(&mut vm, d, "test"), 6.0);
    vm.call_method(d, "dec", &[]).expect("dec");
    assert_eq!(member_number(&mut vm, d, "test"), 5.0);
}

// --- A tiny assembler for hand-written bytecode ---

const END: u8 = 0x00;
const ADD: u8 = 0x0A;
const SUBTRACT: u8 = 0x0B;
const MULTIPLY: u8 = 0x0C;
const DIVIDE: u8 = 0x0D;
const EQUALS: u8 = 0x0E;
const LESS: u8 = 0x0F;
const AND: u8 = 0x10;
const OR: u8 = 0x11;
const NOT: u8 = 0x12;
const STRING_ADD: u8 = 0x21;
const POP: u8 = 0x17;
const GET_VARIABLE: u8 = 0x1C;
const SET_VARIABLE: u8 = 0x1D;
const GET_MEMBER: u8 = 0x4E;
const SET_MEMBER: u8 = 0x4F;
const CALL_FUNCTION: u8 = 0x3D;
const CALL_METHOD: u8 = 0x52;
const NEW_OBJECT: u8 = 0x40;
const RETURN: u8 = 0x3E;
const MODULO: u8 = 0x3F;
const INIT_ARRAY: u8 = 0x42;
const INIT_OBJECT: u8 = 0x43;
const TYPE_OF: u8 = 0x44;
const ENUMERATE2: u8 = 0x55;
const ADD2: u8 = 0x47;
const LESS2: u8 = 0x48;
const EQUALS2: u8 = 0x49;
const TO_NUMBER: u8 = 0x4A;
const TO_STRING: u8 = 0x4B;
const PUSH_DUPLICATE: u8 = 0x4C;
const STACK_SWAP: u8 = 0x4D;
const INCREMENT: u8 = 0x50;
const STRICT_EQUALS: u8 = 0x66;
const BIT_AND: u8 = 0x60;
const BIT_OR: u8 = 0x61;
const BIT_XOR: u8 = 0x62;
const BIT_LSHIFT: u8 = 0x63;
const BIT_RSHIFT: u8 = 0x64;
const BIT_URSHIFT: u8 = 0x65;
const INSTANCE_OF: u8 = 0x54;
const EXTENDS: u8 = 0x69;
const STORE_REGISTER: u8 = 0x87;
const WITH: u8 = 0x94;
const TRY: u8 = 0x8F;
const THROW: u8 = 0x2A;
const IF: u8 = 0x9D;
const JUMP: u8 = 0x99;
const PUSH: u8 = 0x96;
const DEFINE_FUNCTION: u8 = 0x9B;
const DEFINE_FUNCTION2: u8 = 0x8E;

/// A value to push.
#[derive(Clone, Copy)]
enum V<'a> {
    S(&'a str),
    I(i32),
    D(f64),
    B(bool),
    Undef,
    Null,
    R(u8),
}

/// An action: the opcode, and a length-prefixed body for opcodes 0x80 and up.
fn act(opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![opcode];
    if opcode >= 0x80 {
        v.extend_from_slice(&(body.len() as u16).to_le_bytes());
    }
    v.extend_from_slice(body);
    v
}

fn op(opcode: u8) -> Vec<u8> {
    vec![opcode]
}

fn push(values: &[V<'_>]) -> Vec<u8> {
    let mut body = Vec::new();
    for value in values {
        match *value {
            V::S(s) => {
                body.push(0);
                body.extend_from_slice(s.as_bytes());
                body.push(0);
            }
            V::I(i) => {
                body.push(7);
                body.extend_from_slice(&i.to_le_bytes());
            }
            V::D(d) => {
                let bits = d.to_bits();
                body.push(6);
                body.extend_from_slice(&((bits >> 32) as u32).to_le_bytes());
                body.extend_from_slice(&(bits as u32).to_le_bytes());
            }
            V::B(b) => {
                body.push(5);
                body.push(u8::from(b));
            }
            V::Undef => body.push(3),
            V::Null => body.push(2),
            V::R(r) => {
                body.push(4);
                body.push(r);
            }
        }
    }
    act(PUSH, &body)
}

fn jump(offset: i16) -> Vec<u8> {
    act(JUMP, &offset.to_le_bytes())
}

fn if_jump(offset: i16) -> Vec<u8> {
    act(IF, &offset.to_le_bytes())
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

/// `name = expr`
fn store(name: &str, expr: Vec<u8>) -> Vec<u8> {
    let mut v = push(&[V::S(name)]);
    v.extend(expr);
    v.push(SET_VARIABLE);
    v
}

/// The value of a variable.
fn get(name: &str) -> Vec<u8> {
    let mut v = push(&[V::S(name)]);
    v.push(GET_VARIABLE);
    v
}

/// `object.name`
fn member(object: Vec<u8>, name: &str) -> Vec<u8> {
    let mut v = object;
    v.extend(push(&[V::S(name)]));
    v.push(GET_MEMBER);
    v
}

/// The arguments of a call: pushed in reverse, then their count.
fn args_block(args: Vec<Vec<u8>>) -> Vec<u8> {
    let count = args.len() as i32;
    let mut v = Vec::new();
    for a in args.into_iter().rev() {
        v.extend(a);
    }
    v.extend(push(&[V::I(count)]));
    v
}

/// `name(args...)` for a global function.
fn call_fn(name: &str, args: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = args_block(args);
    v.extend(push(&[V::S(name)]));
    v.push(CALL_FUNCTION);
    v
}

/// `new name(args...)`.
fn new_obj(name: &str, args: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = args_block(args);
    v.extend(push(&[V::S(name)]));
    v.push(NEW_OBJECT);
    v
}

/// `object.name(args...)`.
fn method(object: Vec<u8>, name: &str, args: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = args_block(args);
    v.extend(object);
    v.extend(push(&[V::S(name)]));
    v.push(CALL_METHOD);
    v
}

/// DefineFunction2 with registers. `params` are (name, register); 0 means "in the activation".
fn func2(name: &str, params: &[(&str, u8)], flags: u16, registers: u8, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    b.extend_from_slice(&(params.len() as u16).to_le_bytes());
    b.push(registers);
    b.extend_from_slice(&flags.to_le_bytes());
    for (pname, reg) in params {
        b.push(*reg);
        b.extend_from_slice(pname.as_bytes());
        b.push(0);
    }
    b.extend_from_slice(&(body.len() as u16).to_le_bytes());
    b.extend_from_slice(body);
    act(DEFINE_FUNCTION2, &b)
}

/// DefineFunction (the original kind), with named parameters.
fn func1(name: &str, params: &[&str], body: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    b.extend_from_slice(&(params.len() as u16).to_le_bytes());
    for pname in params {
        b.extend_from_slice(pname.as_bytes());
        b.push(0);
    }
    b.extend_from_slice(&(body.len() as u16).to_le_bytes());
    b.extend_from_slice(body);
    act(DEFINE_FUNCTION, &b)
}

/// try { try_body } catch (name) { catch_body } finally { finally_body }
fn try_block(
    catch: Option<(&str, &[u8])>,
    try_body: &[u8],
    finally_body: Option<&[u8]>,
) -> Vec<u8> {
    let mut flags = 0u8;
    if catch.is_some() {
        flags |= 0x01;
    }
    if finally_body.is_some() {
        flags |= 0x02;
    }
    let catch_body: &[u8] = catch.map_or(&[], |(_, b)| b);
    let finally: &[u8] = finally_body.unwrap_or(&[]);

    let mut b = vec![flags];
    b.extend_from_slice(&(try_body.len() as u16).to_le_bytes());
    b.extend_from_slice(&(catch_body.len() as u16).to_le_bytes());
    b.extend_from_slice(&(finally.len() as u16).to_le_bytes());
    // The catch variable name is always present, even without a catch block
    let name = catch.map_or("", |(name, _)| name);
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    b.extend_from_slice(try_body);
    b.extend_from_slice(catch_body);
    b.extend_from_slice(finally);
    act(TRY, &b)
}

/// with (object) { body }
fn with_block(object: Vec<u8>, body: &[u8]) -> Vec<u8> {
    let mut v = object;
    v.extend(act(WITH, &(body.len() as u16).to_le_bytes()));
    v.extend_from_slice(body);
    v
}

fn program(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut v = cat(parts);
    v.push(END);
    v
}

fn run(code: Vec<u8>) -> Vm {
    let mut vm = Vm::new(NullHost);
    vm.run(&Bytecode::new(code)).expect("script failed");
    vm
}

fn number(vm: &mut Vm, name: &str) -> f64 {
    let value = vm.get_variable(name).expect("get");
    vm.to_number(&value).expect("number")
}

fn text(vm: &mut Vm, name: &str) -> String {
    let value = vm.get_variable(name).expect("get");
    vm.to_string(&value).expect("string").to_string()
}

fn truth(vm: &mut Vm, name: &str) -> bool {
    vm.get_variable(name).expect("get").to_boolean()
}

// --- Bytecode-level behaviour ---

#[test]
fn arithmetic() {
    let mut vm = run(program(&[
        store("sum", cat(&[push(&[V::I(2), V::I(3)]), op(ADD)])),
        store(
            "r",
            cat(&[
                get("sum"),
                push(&[V::I(4)]),
                op(MULTIPLY),
                push(&[V::I(6), V::I(3)]),
                op(DIVIDE),
                op(SUBTRACT),
            ]),
        ),
        store("m", cat(&[push(&[V::I(17), V::I(5)]), op(MODULO)])),
    ]));
    assert_eq!(number(&mut vm, "r"), 18.0);
    assert_eq!(number(&mut vm, "m"), 2.0);
}

#[test]
fn bit_operators() {
    let mut vm = run(program(&[
        store("and", cat(&[push(&[V::I(5), V::I(3)]), op(BIT_AND)])),
        store("or", cat(&[push(&[V::I(5), V::I(3)]), op(BIT_OR)])),
        store("xor", cat(&[push(&[V::I(5), V::I(3)]), op(BIT_XOR)])),
        store("shl", cat(&[push(&[V::I(1), V::I(4)]), op(BIT_LSHIFT)])),
        store("sar", cat(&[push(&[V::I(-16), V::I(2)]), op(BIT_RSHIFT)])),
        store("shr", cat(&[push(&[V::I(-16), V::I(28)]), op(BIT_URSHIFT)])),
    ]));
    assert_eq!(number(&mut vm, "and"), 1.0);
    assert_eq!(number(&mut vm, "or"), 7.0);
    assert_eq!(number(&mut vm, "xor"), 6.0);
    assert_eq!(number(&mut vm, "shl"), 16.0);
    assert_eq!(number(&mut vm, "sar"), -4.0);
    assert_eq!(number(&mut vm, "shr"), 15.0);
}

#[test]
fn string_operators() {
    let mut vm = run(program(&[
        store("a", cat(&[push(&[V::S("a"), V::S("b")]), op(STRING_ADD)])),
        store("b", cat(&[push(&[V::S("x"), V::I(1)]), op(ADD2)])),
        store("c", cat(&[push(&[V::I(1), V::I(2)]), op(ADD2)])),
    ]));
    assert_eq!(text(&mut vm, "a"), "ab");
    assert_eq!(text(&mut vm, "b"), "x1");
    // Numbers add, they don't concatenate
    assert_eq!(number(&mut vm, "c"), 3.0);
}

#[test]
fn number_formatting() {
    let mut vm = run(program(&[
        store(
            "third",
            cat(&[push(&[V::I(1), V::I(3)]), op(DIVIDE), op(TO_STRING)]),
        ),
        store(
            "sum",
            cat(&[push(&[V::D(0.1), V::D(0.2)]), op(ADD), op(TO_STRING)]),
        ),
        store("big", cat(&[push(&[V::D(1e21)]), op(TO_STRING)])),
        store("neg", cat(&[push(&[V::I(-42)]), op(TO_STRING)])),
    ]));
    assert_eq!(text(&mut vm, "third"), "0.333333333333333");
    assert_eq!(text(&mut vm, "sum"), "0.3");
    assert_eq!(text(&mut vm, "big"), "1e+21");
    assert_eq!(text(&mut vm, "neg"), "-42");
}

#[test]
fn comparisons() {
    let mut vm = run(program(&[
        // "10" < "9" compares strings
        store("strings", cat(&[push(&[V::S("10"), V::S("9")]), op(LESS2)])),
        // 10 < 9 compares numbers
        store("numbers", cat(&[push(&[V::I(10), V::I(9)]), op(LESS2)])),
        store("loose", cat(&[push(&[V::I(1), V::S("1")]), op(EQUALS2)])),
        store(
            "strict",
            cat(&[push(&[V::I(1), V::S("1")]), op(STRICT_EQUALS)]),
        ),
        store("nullish", cat(&[push(&[V::Undef, V::Null]), op(EQUALS2)])),
    ]));
    assert!(truth(&mut vm, "strings"));
    assert!(!truth(&mut vm, "numbers"));
    assert!(truth(&mut vm, "loose"));
    assert!(!truth(&mut vm, "strict"));
    assert!(truth(&mut vm, "nullish"));
}

/// ToNumber(null) is 0 and ToNumber(undefined) is NaN. A movie reads a missing value as null
/// (`ToNumber(GetValue(name)) != 0` makes a flag false), so a null must not look like a number
/// that is not zero.
#[test]
fn to_number_of_null_is_zero() {
    let mut vm = run(program(&[
        store(
            "null_is_zero",
            cat(&[
                push(&[V::Null]),
                op(TO_NUMBER),
                push(&[V::I(0)]),
                op(EQUALS2),
            ]),
        ),
        store(
            "undefined_is_nan",
            cat(&[
                push(&[V::Undef]),
                op(TO_NUMBER),
                push(&[V::I(0)]),
                op(EQUALS2),
            ]),
        ),
        store(
            "flag",
            cat(&[
                push(&[V::Null]),
                op(TO_NUMBER),
                push(&[V::I(0)]),
                op(EQUALS2),
                op(NOT),
            ]),
        ),
    ]));
    assert!(truth(&mut vm, "null_is_zero"));
    assert!(!truth(&mut vm, "undefined_is_nan"));
    assert!(!truth(&mut vm, "flag"));
}

#[test]
fn type_of() {
    let mut vm = run(program(&[
        store("n", cat(&[push(&[V::I(5)]), op(TYPE_OF)])),
        store("s", cat(&[push(&[V::S("s")]), op(TYPE_OF)])),
        store("u", cat(&[push(&[V::Undef]), op(TYPE_OF)])),
        store("b", cat(&[push(&[V::B(true)]), op(TYPE_OF)])),
    ]));
    assert_eq!(text(&mut vm, "n"), "number");
    assert_eq!(text(&mut vm, "s"), "string");
    assert_eq!(text(&mut vm, "u"), "undefined");
    assert_eq!(text(&mut vm, "b"), "boolean");
}

#[test]
fn logic_and_jumps() {
    // r = !(true && false) || false
    let mut vm = run(program(&[store(
        "r",
        cat(&[
            push(&[V::B(true), V::B(false)]),
            op(AND),
            op(NOT),
            push(&[V::B(false)]),
            op(OR),
        ]),
    )]));
    assert!(truth(&mut vm, "r"));
}

#[test]
fn closures_capture_their_scope() {
    // function makeAdder(n) { return function (x) { return x + n; }; }
    let inner = func2(
        "",
        &[("x", 0)],
        0,
        4,
        &cat(&[get("x"), get("n"), op(ADD), op(RETURN)]),
    );
    let make_adder = func1("makeAdder", &["n"], &cat(&[inner, op(RETURN)]));

    let mut vm = run(program(&[
        make_adder,
        store("add5", call_fn("makeAdder", vec![push(&[V::I(5)])])),
        store("r", call_fn("add5", vec![push(&[V::I(10)])])),
        store("other", call_fn("add5", vec![push(&[V::I(1)])])),
    ]));
    assert_eq!(number(&mut vm, "r"), 15.0);
    assert_eq!(number(&mut vm, "other"), 6.0);
}

#[test]
fn prototypes_and_this() {
    // function Point(x) { this.x = x; }
    // Point.prototype.double = function () { return this.x * 2; };
    let ctor = func1(
        "Point",
        &["x"],
        &cat(&[
            push(&[V::S("this")]),
            op(GET_VARIABLE),
            push(&[V::S("x")]),
            get("x"),
            op(SET_MEMBER),
        ]),
    );
    let double = func1(
        "",
        &[],
        &cat(&[
            get("this"),
            push(&[V::S("x")]),
            op(GET_MEMBER),
            push(&[V::I(2)]),
            op(MULTIPLY),
            op(RETURN),
        ]),
    );
    let mut vm = run(program(&[
        ctor,
        store("proto", member(get("Point"), "prototype")),
        store("double", double),
        // Point.prototype.double = double
        cat(&[
            get("proto"),
            push(&[V::S("double")]),
            get("double"),
            op(SET_MEMBER),
        ]),
        store("p", new_obj("Point", vec![push(&[V::I(7)])])),
        store("r", method(get("p"), "double", vec![])),
    ]));
    assert_eq!(number(&mut vm, "r"), 14.0);
}

#[test]
fn rectangle_edges_are_accessors() {
    // new Rectangle(10, 20, 30, 40): left 10, right 40, top 20, bottom 60 (the tactics picker's `.left` and `.bottom`)
    let rc = |name: &str| {
        store(
            name,
            member(
                new_obj(
                    "Rectangle",
                    vec![
                        push(&[V::I(10)]),
                        push(&[V::I(20)]),
                        push(&[V::I(30)]),
                        push(&[V::I(40)]),
                    ],
                ),
                name,
            ),
        )
    };
    let mut vm = run(program(&[rc("left"), rc("right"), rc("top"), rc("bottom")]));
    assert_eq!(number(&mut vm, "left"), 10.0);
    assert_eq!(number(&mut vm, "right"), 40.0);
    assert_eq!(number(&mut vm, "top"), 20.0);
    assert_eq!(number(&mut vm, "bottom"), 60.0);
}

#[test]
fn try_catch_throw() {
    let try_body = cat(&[push(&[V::S("boom")]), op(THROW)]);
    let catch_body = store("r", get("e"));
    let mut vm = run(program(&[try_block(
        Some(("e", catch_body.as_slice())),
        &try_body,
        None,
    )]));
    assert_eq!(text(&mut vm, "r"), "boom");
}

#[test]
fn finally_runs_after_try() {
    let try_body = store("r", push(&[V::I(1)]));
    let finally_body = store("r", cat(&[get("r"), push(&[V::I(10)]), op(ADD)]));
    let mut vm = run(program(&[try_block(
        None,
        &try_body,
        Some(finally_body.as_slice()),
    )]));
    assert_eq!(number(&mut vm, "r"), 11.0);
}

#[test]
fn uncaught_throw_is_an_error() {
    let mut vm = Vm::new(NullHost);
    let result = vm.run(&Bytecode::new(program(&[push(&[V::S("x")]), op(THROW)])));
    assert!(matches!(result, Err(Error::Thrown(_))));
}

#[test]
fn malformed_bytecode_is_an_error() {
    let mut vm = Vm::new(NullHost);
    // Push with an unknown type
    let result = vm.run(&Bytecode::new(vec![PUSH, 1, 0, 0x63]));
    assert!(matches!(result, Err(Error::Malformed(_))));
    // An action that runs past the end of the code
    let result = vm.run(&Bytecode::new(vec![0x8B]));
    assert!(matches!(result, Err(Error::Malformed(_))));
}

#[test]
fn while_loop_sums_numbers() {
    // sum = 0; i = 1; while (i < 11) { sum = sum + i; i = i + 1; }
    let body = cat(&[
        store("sum", cat(&[get("sum"), get("i"), op(ADD)])),
        store("i", cat(&[get("i"), push(&[V::I(1)]), op(ADD)])),
    ]);
    let cond = cat(&[get("i"), push(&[V::I(11)]), op(LESS2), op(NOT)]);
    let exit = if_jump((body.len() + 5) as i16);
    let back_len = cond.len() + exit.len() + body.len() + 5;
    let back = jump(-(back_len as i16));

    let mut vm = run(program(&[
        store("sum", push(&[V::I(0)])),
        store("i", push(&[V::I(1)])),
        cond,
        exit,
        body,
        back,
    ]));
    assert_eq!(number(&mut vm, "sum"), 55.0);
}

#[test]
fn recursion_factorial() {
    // function fact(n) { if (n < 2) return 1; return n * fact(n - 1); }
    let skip = push(&[V::I(1)]);
    let ret1 = cat(&[skip, op(RETURN)]);
    let cond = cat(&[get("n"), push(&[V::I(2)]), op(LESS), op(NOT)]);
    let jump_over = if_jump(ret1.len() as i16);
    let rest = cat(&[
        get("n"),
        call_fn(
            "fact",
            vec![cat(&[get("n"), push(&[V::I(1)]), op(SUBTRACT)])],
        ),
        op(MULTIPLY),
        op(RETURN),
    ]);
    let body = cat(&[cond, jump_over, ret1, rest]);
    let mut vm = run(program(&[
        func1("fact", &["n"], &body),
        store("r", call_fn("fact", vec![push(&[V::I(10)])])),
    ]));
    assert_eq!(number(&mut vm, "r"), 3_628_800.0);
}

#[test]
fn arrays_and_methods() {
    let mut vm = run(program(&[
        // [1, 2, 3]
        store(
            "a",
            cat(&[push(&[V::I(3), V::I(2), V::I(1), V::I(3)]), op(INIT_ARRAY)]),
        ),
        store("len", member(get("a"), "length")),
        // a.push(4)
        store("pushed", method(get("a"), "push", vec![push(&[V::I(4)])])),
        store("joined", method(get("a"), "join", vec![push(&[V::S("-")])])),
    ]));
    assert_eq!(number(&mut vm, "len"), 3.0);
    assert_eq!(number(&mut vm, "pushed"), 4.0);
    assert_eq!(text(&mut vm, "joined"), "1-2-3-4");
}

#[test]
fn array_sort_flags() {
    // [10, 2, 3].sort(NUMERIC) gives [2, 3, 10]; the text sort gives [10, 2, 3]
    let mut vm = run(program(&[
        store(
            "a",
            cat(&[push(&[V::I(3), V::I(2), V::I(10), V::I(3)]), op(INIT_ARRAY)]),
        ),
        cat(&[method(get("a"), "sort", vec![push(&[V::I(16)])]), op(POP)]),
        store("first", member(get("a"), "0")),
        store("last", member(get("a"), "2")),
    ]));
    assert_eq!(number(&mut vm, "first"), 2.0);
    assert_eq!(number(&mut vm, "last"), 10.0);
}

#[test]
fn function_registers() {
    // function f(x) { return x + 1; }   (x in register 1)
    let f = func2(
        "f",
        &[("x", 1)],
        0,
        4,
        &cat(&[push(&[V::R(1), V::I(1)]), op(ADD), op(RETURN)]),
    );
    // function count() { return arguments.length; }  (arguments preloaded into register 1)
    let count = func2(
        "count",
        &[],
        0x0004,
        2,
        &cat(&[push(&[V::R(1), V::S("length")]), op(GET_MEMBER), op(RETURN)]),
    );
    // function store() { r2 = 10; return r2; }  (STORE_REGISTER keeps the value on the stack)
    let store_reg = func2(
        "storeReg",
        &[],
        0,
        4,
        &cat(&[
            push(&[V::I(10)]),
            act(STORE_REGISTER, &[2]),
            op(POP),
            push(&[V::R(2)]),
            op(RETURN),
        ]),
    );
    let mut vm = run(program(&[
        f,
        count,
        store_reg,
        store("r", call_fn("f", vec![push(&[V::I(41)])])),
        store(
            "n",
            call_fn(
                "count",
                vec![push(&[V::I(1)]), push(&[V::I(2)]), push(&[V::I(3)])],
            ),
        ),
        store("s", call_fn("storeReg", vec![])),
    ]));
    assert_eq!(number(&mut vm, "r"), 42.0);
    assert_eq!(number(&mut vm, "n"), 3.0);
    assert_eq!(number(&mut vm, "s"), 10.0);
}

#[test]
fn with_statement_scopes_an_object() {
    // with ({x: 7}) { r = x; }
    let object = push(&[V::S("x"), V::I(7), V::I(1)]);
    let object = cat(&[object, op(INIT_OBJECT)]);
    let body = store("r", get("x"));
    let mut vm = run(program(&[with_block(object, &body)]));
    assert_eq!(number(&mut vm, "r"), 7.0);
}

#[test]
fn enumerate_counts_keys() {
    // var o = {a: 1, b: 2, c: 3}; count = 0;
    // for (k in o) count++;
    let object = cat(&[
        push(&[
            V::S("a"),
            V::I(1),
            V::S("b"),
            V::I(2),
            V::S("c"),
            V::I(3),
            V::I(3),
        ]),
        op(INIT_OBJECT),
    ]);
    // Layout: [loop_top][exit: IF null -> end][body: POP, count++][back: JUMP to loop_top][end: POP]
    let loop_top = cat(&[op(PUSH_DUPLICATE), push(&[V::Null]), op(EQUALS2)]);
    let body = cat(&[
        op(POP),
        store("count", cat(&[get("count"), push(&[V::I(1)]), op(ADD)])),
    ]);
    let exit = if_jump((body.len() + 5) as i16);
    let back = jump(-((loop_top.len() + exit.len() + body.len() + 5) as i16));
    let mut vm = run(program(&[
        store("count", push(&[V::I(0)])),
        store("o", object),
        cat(&[get("o"), op(ENUMERATE2)]),
        loop_top,
        exit,
        body,
        back,
        op(POP),
    ]));
    assert_eq!(number(&mut vm, "count"), 3.0);
}

#[test]
fn enumerate_visits_the_newest_key_first() {
    // var o = new Object(); o.a = 1; o.b = 2; o.c = 3; order = "";
    // for (k in o) order += k;   (Flash visits the property added last first)
    let add = |name: &'static str| cat(&[get("o"), push(&[V::S(name), V::I(1)]), op(SET_MEMBER)]);
    let loop_top = cat(&[op(PUSH_DUPLICATE), push(&[V::Null]), op(EQUALS2)]);
    // The name is on the stack: order = order + name, then the name is gone
    let body = cat(&[
        get("order"),
        op(STACK_SWAP),
        op(ADD2),
        push(&[V::S("order")]),
        op(STACK_SWAP),
        op(SET_VARIABLE),
    ]);
    let exit = if_jump((body.len() + 5) as i16);
    let back = jump(-((loop_top.len() + exit.len() + body.len() + 5) as i16));
    let mut vm = run(program(&[
        store("order", push(&[V::S("")])),
        store("o", new_obj("Object", vec![])),
        add("a"),
        add("b"),
        add("c"),
        cat(&[get("o"), op(ENUMERATE2)]),
        loop_top,
        exit,
        body,
        back,
        op(POP),
    ]));
    assert_eq!(text(&mut vm, "order"), "cba");
}

#[test]
fn string_builtins() {
    let mut vm = run(program(&[
        store(
            "joined",
            method(
                method(
                    push(&[V::S("Hello World")]),
                    "split",
                    vec![push(&[V::S(" ")])],
                ),
                "join",
                vec![push(&[V::S("|")])],
            ),
        ),
        store(
            "sub",
            method(
                push(&[V::S("abcdef")]),
                "substr",
                vec![push(&[V::I(1)]), push(&[V::I(3)])],
            ),
        ),
        store(
            "idx",
            method(push(&[V::S("abc")]), "indexOf", vec![push(&[V::S("c")])]),
        ),
        store("upper", method(push(&[V::S("a,b")]), "toUpperCase", vec![])),
        store("len", member(push(&[V::S("héllo")]), "length")),
    ]));
    assert_eq!(text(&mut vm, "joined"), "Hello|World");
    assert_eq!(text(&mut vm, "sub"), "bcd");
    assert_eq!(number(&mut vm, "idx"), 2.0);
    assert_eq!(text(&mut vm, "upper"), "A,B");
    assert_eq!(number(&mut vm, "len"), 5.0);
}

#[test]
fn number_and_global_functions() {
    let mut vm = run(program(&[
        store(
            "hex",
            method(push(&[V::I(255)]), "toString", vec![push(&[V::I(16)])]),
        ),
        store(
            "pi",
            call_fn("parseInt", vec![push(&[V::S("ff")]), push(&[V::I(16)])]),
        ),
        store("px", call_fn("parseInt", vec![push(&[V::S("0x1F")])])),
        store("pf", call_fn("parseFloat", vec![push(&[V::S("3.5abc")])])),
        store("esc", call_fn("escape", vec![push(&[V::S("a b")])])),
        store("unesc", call_fn("unescape", vec![push(&[V::S("%u0041")])])),
    ]));
    assert_eq!(text(&mut vm, "hex"), "ff");
    assert_eq!(number(&mut vm, "pi"), 255.0);
    assert_eq!(number(&mut vm, "px"), 31.0);
    assert_eq!(number(&mut vm, "pf"), 3.5);
    assert_eq!(text(&mut vm, "esc"), "a%20b");
    assert_eq!(text(&mut vm, "unesc"), "A");
}

#[test]
fn add_property_getter() {
    // var g = function () { return 42; }; var o = {}; o.addProperty("v", g, null); r = o.v;
    let getter = func1("", &[], &cat(&[push(&[V::I(42)]), op(RETURN)]));
    let mut vm = run(program(&[
        store("g", getter),
        store("o", cat(&[push(&[V::I(0)]), op(INIT_OBJECT)])),
        cat(&[
            method(
                get("o"),
                "addProperty",
                vec![push(&[V::S("v")]), get("g"), push(&[V::Null])],
            ),
            op(POP),
        ]),
        store("r", member(get("o"), "v")),
    ]));
    assert_eq!(number(&mut vm, "r"), 42.0);
}

#[test]
fn extends_and_instanceof() {
    let mut vm = run(program(&[
        store("Base", func1("", &[], &[])),
        store("Derived", func1("", &[], &[])),
        cat(&[get("Derived"), get("Base"), op(EXTENDS)]),
        store("d", new_obj("Derived", vec![])),
        store("r", cat(&[get("d"), get("Base"), op(INSTANCE_OF)])),
    ]));
    assert!(truth(&mut vm, "r"));
}

#[test]
fn host_receives_calls() {
    #[derive(Default)]
    struct Recorder {
        log: Rc<RefCell<Vec<String>>>,
    }
    impl MovieHost for Recorder {
        fn clip_goto_frame(&mut self, clip: ClipId, frame: u32, play: bool) {
            self.log
                .borrow_mut()
                .push(format!("goto {} {} {}", clip.0, frame, play));
        }
        fn trace(&mut self, message: &str) {
            self.log.borrow_mut().push(format!("trace {message}"));
        }
        fn fscommand(&mut self, command: &str, argument: &str) -> HostValue {
            self.log
                .borrow_mut()
                .push(format!("fscommand {command} {argument}"));
            HostValue::Undefined
        }
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let mut vm = Vm::new(Recorder {
        log: Rc::clone(&log),
    });
    let code = program(&[
        call_fn("trace", vec![push(&[V::S("hi")])]),
        method(get("_root"), "gotoAndPlay", vec![push(&[V::I(5)])]),
        op(POP),
        call_fn("fscommand", vec![push(&[V::S("quit")]), push(&[V::S("")])]),
    ]);
    vm.run(&Bytecode::new(code)).expect("run");
    assert_eq!(
        *log.borrow(),
        vec![
            "trace hi".to_string(),
            "goto 0 4 true".to_string(),
            "fscommand quit ".to_string()
        ]
    );
}

#[test]
fn external_call_can_store_an_array_under_root() {
    // The engine answers some ExternalInterface calls by setting `_root.<name>` to an array
    // (`GetAbilityAttributes` sets `_root.ReturnedAbilityAttributes`), which the script then reads
    #[derive(Default)]
    struct Answers {
        pending: Vec<(String, Vec<HostValue>)>,
    }
    impl MovieHost for Answers {
        fn external_call(&mut self, _name: &str, _args: &[HostValue]) -> HostValue {
            self.pending.push((
                "_root.Returned".to_string(),
                vec![HostValue::Number(7.0), HostValue::String("icon".into())],
            ));
            HostValue::Undefined
        }
        fn take_root_arrays(&mut self) -> Vec<(String, Vec<HostValue>)> {
            std::mem::take(&mut self.pending)
        }
    }

    let mut vm = Vm::new(Answers::default());
    let interface = member(member(get("flash"), "external"), "ExternalInterface");
    let code = program(&[
        method(interface, "call", vec![push(&[V::S("Ask")])]),
        op(POP),
        store("n", member(get("Returned"), "length")),
        store("first", member(get("Returned"), "0")),
        store("second", member(get("Returned"), "1")),
    ]);
    vm.run(&Bytecode::new(code)).expect("run");
    assert_eq!(number(&mut vm, "n"), 2.0);
    assert_eq!(number(&mut vm, "first"), 7.0);
    assert_eq!(text(&mut vm, "second"), "icon");
}

#[test]
fn clip_properties_go_through_the_host() {
    #[derive(Default)]
    struct Clips {
        x: Rc<RefCell<f64>>,
    }
    impl MovieHost for Clips {
        fn clip_get(&mut self, _clip: ClipId, prop: ClipProperty) -> HostValue {
            match prop {
                ClipProperty::X => HostValue::Number(*self.x.borrow()),
                ClipProperty::Name => HostValue::String("main".into()),
                _ => HostValue::Undefined,
            }
        }
        fn clip_set(&mut self, _clip: ClipId, prop: ClipProperty, value: HostValue) {
            if let (ClipProperty::X, HostValue::Number(n)) = (prop, value) {
                *self.x.borrow_mut() = n;
            }
        }
    }

    let x = Rc::new(RefCell::new(3.0));
    let mut vm = Vm::new(Clips { x: Rc::clone(&x) });
    let code = program(&[
        store("before", member(get("_root"), "_x")),
        cat(&[
            get("_root"),
            push(&[V::S("_x")]),
            push(&[V::I(9)]),
            op(SET_MEMBER),
        ]),
        store("after", member(get("_root"), "_x")),
        store("name", member(get("_root"), "_name")),
        store("target", member(get("_root"), "_target")),
    ]);
    vm.run(&Bytecode::new(code)).expect("run");
    assert_eq!(number(&mut vm, "before"), 3.0);
    assert_eq!(number(&mut vm, "after"), 9.0);
    assert_eq!(*x.borrow(), 9.0);
    assert_eq!(text(&mut vm, "name"), "main");
    assert_eq!(text(&mut vm, "target"), "_level0");
}

#[test]
fn intervals_run_when_due() {
    #[derive(Default)]
    struct Clock {
        now: Rc<RefCell<u32>>,
    }
    impl MovieHost for Clock {
        fn time_ms(&mut self) -> u32 {
            *self.now.borrow()
        }
    }

    let now = Rc::new(RefCell::new(0));
    let mut vm = Vm::new(Clock {
        now: Rc::clone(&now),
    });
    let tick = func1(
        "tick",
        &[],
        &store("ticks", cat(&[get("ticks"), push(&[V::I(1)]), op(ADD)])),
    );
    vm.run(&Bytecode::new(program(&[
        store("ticks", push(&[V::I(0)])),
        tick,
        call_fn("setInterval", vec![get("tick"), push(&[V::I(100)])]),
        op(POP),
    ])))
    .expect("run");

    *now.borrow_mut() = 50;
    vm.update_intervals();
    assert_eq!(number(&mut vm, "ticks"), 0.0);
    *now.borrow_mut() = 100;
    vm.update_intervals();
    assert_eq!(number(&mut vm, "ticks"), 1.0);
    *now.borrow_mut() = 200;
    vm.update_intervals();
    assert_eq!(number(&mut vm, "ticks"), 2.0);
}

#[test]
fn stage_and_date() {
    let mut vm = Vm::new(NullHost);
    vm.set_stage_size(640, 480);
    vm.run(&Bytecode::new(program(&[
        store("w", member(get("Stage"), "width")),
        store(
            "year",
            method(
                new_obj("Date", vec![push(&[V::I(0)])]),
                "getFullYear",
                vec![],
            ),
        ),
        store(
            "day",
            method(new_obj("Date", vec![push(&[V::I(0)])]), "getDay", vec![]),
        ),
    ])))
    .expect("run");
    assert_eq!(number(&mut vm, "w"), 640.0);
    assert_eq!(number(&mut vm, "year"), 1970.0);
    assert_eq!(number(&mut vm, "day"), 4.0);
}

#[test]
fn garbage_collection_frees_unreachable_objects() {
    let mut vm = Vm::new(NullHost);
    vm.collect_garbage();
    let base = vm.object_count();

    // A sweep runs once 512 objects have been allocated since the last one (see `Vm::collect_garbage`)
    for _ in 0..600 {
        vm.new_object();
    }
    assert!(vm.object_count() >= base + 600);

    let kept = vm.new_object();
    vm.pin(kept);
    vm.set_member(kept, "v", Value::from(1.0)).expect("set");
    vm.collect_garbage();
    assert_eq!(vm.object_count(), base + 1);
    assert_eq!(member_number(&mut vm, kept, "v"), 1.0);

    vm.unpin(kept);
    for _ in 0..512 {
        vm.new_object();
    }
    vm.collect_garbage();
    assert_eq!(vm.object_count(), base);
}

#[test]
fn garbage_collection_keeps_reachable_objects() {
    let mut vm = run(program(&[store(
        "o",
        cat(&[push(&[V::S("v"), V::I(5), V::I(1)]), op(INIT_OBJECT)]),
    )]));
    vm.collect_garbage();
    let o = vm
        .get_variable("o")
        .expect("get")
        .as_object()
        .expect("object");
    assert_eq!(member_number(&mut vm, o, "v"), 5.0);
}

#[test]
fn calling_a_missing_global_is_an_error() {
    let mut vm = Vm::new(NullHost);
    assert!(matches!(
        vm.call_global("nothere", &[]),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        vm.create_object("Nothere", &[]),
        Err(Error::NotFound(_))
    ));
}

/// The area map (map.gfx) calls `UpdateMap` on `Map.cm_SharedMap`, an instance the Map constructor makes of
/// `SharedLibrary.SharedMap`, whose methods are on the class's prototype. A call on `Map` itself (which has no such
/// method) answers Undefined and is recorded as missing; the instance's call runs the prototype's method.
#[test]
fn a_prototype_method_runs_on_the_instance_and_a_call_on_the_wrong_object_is_recorded() {
    // SharedLibrary = new Object();
    // SharedLibrary.SharedMap = function () {};
    // SharedLibrary.SharedMap.prototype.UpdateMap = function () { this.updated = 1; };
    // Map = new Object();
    let shared_map = func1("", &[], &[]);
    let update = func1(
        "",
        &[],
        &cat(&[
            get("this"),
            push(&[V::S("updated")]),
            push(&[V::I(1)]),
            op(SET_MEMBER),
        ]),
    );
    let mut vm = run(program(&[
        store("SharedLibrary", new_obj("Object", vec![])),
        cat(&[
            get("SharedLibrary"),
            push(&[V::S("SharedMap")]),
            shared_map,
            op(SET_MEMBER),
        ]),
        cat(&[
            member(member(get("SharedLibrary"), "SharedMap"), "prototype"),
            push(&[V::S("UpdateMap")]),
            update,
            op(SET_MEMBER),
        ]),
        store("Map", new_obj("Object", vec![])),
    ]));

    // The Map constructor's `cm_SharedMap = new SharedLibrary.SharedMap()`
    let instance = vm
        .create_object("SharedLibrary.SharedMap", &[])
        .expect("new")
        .as_object()
        .expect("object");
    let map = vm
        .get_variable("Map")
        .expect("get")
        .as_object()
        .expect("object");
    vm.set_member(map, "cm_SharedMap", Value::Object(instance))
        .expect("set");

    // The wrong object: Map has no UpdateMap. Undefined, and recorded once.
    let r = vm.call_path("Map", "UpdateMap", &[]).expect("call");
    assert!(matches!(r, Value::Undefined));
    vm.call_path("Map", "UpdateMap", &[]).expect("call");
    assert_eq!(vm.missing_methods(), ["Map.UpdateMap".to_string()]);
    assert!(!vm.has_member(map, "updated"));

    // The instance: the prototype's method runs with the instance as `this`
    vm.call_path("Map.cm_SharedMap", "UpdateMap", &[])
        .expect("call");
    assert_eq!(member_number(&mut vm, instance, "updated"), 1.0);
    assert_eq!(vm.missing_methods(), ["Map.UpdateMap".to_string()]);
}
