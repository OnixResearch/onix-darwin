// swift-tools-version: 6.0
// SPDX-License-Identifier: Apache-2.0

import Foundation
import PackageDescription

let ffiLibDir = ProcessInfo.processInfo.environment["ONIX_MESH_FFI_LIB_DIR"]

var ffiLinkerSettings: [LinkerSetting] = [
    .linkedFramework("Security", .when(platforms: [.iOS, .macOS])),
    .linkedFramework("LocalAuthentication", .when(platforms: [.iOS, .macOS])),
]

if let ffiLibDir, !ffiLibDir.isEmpty {
    ffiLinkerSettings.append(contentsOf: [
        .unsafeFlags(["-L\(ffiLibDir)"]),
        .linkedLibrary("onix_mesh_ffi"),
    ])
}

let package = Package(
    name: "OnixSecureEnclaveLease",
    platforms: [
        .iOS(.v17),
        .macOS(.v14),
    ],
    products: [
        .library(
            name: "OnixSecureEnclaveLease",
            targets: ["OnixSecureEnclaveLease"]
        ),
    ],
    targets: [
        .target(
            name: "COnixMeshFFI",
            path: "Sources/COnixMeshFFI",
            publicHeadersPath: "include"
        ),
        .target(
            name: "OnixSecureEnclaveLease",
            dependencies: ["COnixMeshFFI"],
            path: "Sources/OnixSecureEnclaveLease",
            linkerSettings: ffiLinkerSettings
        ),
        .testTarget(
            name: "OnixSecureEnclaveLeaseTests",
            dependencies: ["OnixSecureEnclaveLease", "COnixMeshFFI"],
            path: "Tests/OnixSecureEnclaveLeaseTests",
            linkerSettings: ffiLinkerSettings
        ),
    ],
    swiftLanguageModes: [.v6]
)
