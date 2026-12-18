// SPDX-License-Identifier: Apache-2.0
// onix-ios-window-host: Per-window macOS Catalyst / iOSSupport / PlayCover host daemon
// Implements the unified `onix-ios-window-v1` wire protocol.

import Foundation
import AppKit
import CoreGraphics
import ScreenCaptureKit
import CoreMedia
import CoreVideo
import ImageIO
import UniformTypeIdentifiers
import ApplicationServices
import MachO
import Darwin

// MARK: - Protocol Constants (onix-ios-window-v1)

enum WireMsgType: UInt16 {
    case frameBGRA = 1
    case frameJPEG = 2
    case metaJSON = 3
    case frameDmabufFD = 4
}

enum FrameFormat: String {
    case bgra
    case jpeg
}

let PROTOCOL_MAGIC: [UInt8] = [0x4F, 0x4E, 0x49, 0x58] // "ONIX"
let PROTOCOL_VERSION: UInt16 = 1

// MARK: - Thread-safe Binary Frame Writer (stdout)

final class FrameWriter: @unchecked Sendable {
    private let lock = NSLock()
    private var brokenPipe = false

    var isClosed: Bool {
        lock.lock()
        defer { lock.unlock() }
        return brokenPipe
    }

    @discardableResult
    func writeFrame(type: WireMsgType, width: UInt32, height: UInt32, payload: Data) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if brokenPipe { return false }

        // Exact 20-byte little-endian packed header:
        // [0..4]  magic "ONIX"
        // [4..6]  version u16 LE (= 1)
        // [6..8]  msg_type u16 LE
        // [8..12] width u32 LE
        // [12..16] height u32 LE
        // [16..20] payload_len u32 LE
        var header = Data(capacity: 20)
        header.append(contentsOf: PROTOCOL_MAGIC)
        var ver = PROTOCOL_VERSION.littleEndian
        var msg = type.rawValue.littleEndian
        var w = width.littleEndian
        var h = height.littleEndian
        var len = UInt32(payload.count).littleEndian
        withUnsafeBytes(of: &ver) { header.append(contentsOf: $0) }
        withUnsafeBytes(of: &msg) { header.append(contentsOf: $0) }
        withUnsafeBytes(of: &w) { header.append(contentsOf: $0) }
        withUnsafeBytes(of: &h) { header.append(contentsOf: $0) }
        withUnsafeBytes(of: &len) { header.append(contentsOf: $0) }

        if !writeAll(fd: STDOUT_FILENO, data: header) {
            brokenPipe = true
            return false
        }
        if !payload.isEmpty && !writeAll(fd: STDOUT_FILENO, data: payload) {
            brokenPipe = true
            return false
        }
        return true
    }

    @discardableResult
    func writeMetaJSON(_ dict: [String: Any]) -> Bool {
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: [.sortedKeys, .withoutEscapingSlashes]) else {
            return false
        }
        return writeFrame(type: .metaJSON, width: 0, height: 0, payload: data)
    }

    private func writeAll(fd: Int32, data: Data) -> Bool {
        return data.withUnsafeBytes { rawBuf -> Bool in
            guard let basePtr = rawBuf.baseAddress else { return true }
            var totalWritten = 0
            let count = rawBuf.count
            while totalWritten < count {
                let n = Darwin.write(fd, basePtr.advanced(by: totalWritten), count - totalWritten)
                if n > 0 {
                    totalWritten += n
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
    }
}

func logStderr(_ message: String) {
    let line = "[onix-ios-window-host] \(message)\n"
    if let data = line.data(using: .utf8) {
        data.withUnsafeBytes { buf in
            if let ptr = buf.baseAddress {
                _ = Darwin.write(STDERR_FILENO, ptr, buf.count)
            }
        }
    }
}

func printJSON(_ value: Any) {
    let opts: JSONSerialization.WritingOptions = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
    guard let data = try? JSONSerialization.data(withJSONObject: value, options: opts),
          let str = String(data: data, encoding: .utf8) else {
        logStderr("Failed to encode JSON output")
        exit(1)
    }
    print(str)
}

// MARK: - Permissions & Environment Inspection

func isGuiSessionActive() -> Bool {
    guard let cfDict = CGSessionCopyCurrentDictionary() as? [String: Any] else {
        return false
    }
    if let onConsole = cfDict["kCGSSessionOnConsoleKey"] as? Bool {
        return onConsole
    }
    if let onConsoleNum = cfDict["kCGSSessionOnConsoleKey"] as? NSNumber {
        return onConsoleNum.boolValue
    }
    return true
}

func isPlayCoverInstalled() -> Bool {
    let fm = FileManager.default
    let home = fm.homeDirectoryForCurrentUser.path
    let paths = [
        "/Applications/PlayCover.app",
        "\(home)/Applications/PlayCover.app",
        "\(home)/Library/Containers/io.playcover.PlayCover"
    ]
    return paths.contains { fm.fileExists(atPath: $0) }
}

func permissionInstructions(screenRecording: Bool, accessibility: Bool) -> [String] {
    var out: [String] = []
    if !screenRecording {
        out.append("Screen Recording TCC is not granted for this session. On macOS, open System Settings -> Privacy & Security -> Screen & System Audio Recording and enable the parent terminal / sshd-keygen-wrapper / host app, then reconnect.")
    }
    if !accessibility {
        out.append("Accessibility TCC is not granted for this session. For input injection (mouse/keyboard), open System Settings -> Privacy & Security -> Accessibility and enable the parent terminal / sshd-keygen-wrapper / host app.")
    }
    return out
}

func runCheckPermissions() {
    let screenGranted = CGPreflightScreenCaptureAccess()
    let axGranted = AXIsProcessTrusted()
    let guiActive = isGuiSessionActive()
    let iosSupport = FileManager.default.fileExists(atPath: "/System/iOSSupport")
    let osVer = ProcessInfo.processInfo.operatingSystemVersion
    let osVerStr = "\(osVer.majorVersion).\(osVer.minorVersion).\(osVer.patchVersion)"

    let report: [String: Any] = [
        "screen_recording_granted": screenGranted,
        "accessibility_granted": axGranted,
        "gui_session_active": guiActive,
        "iossupport_present": iosSupport,
        "playcover_installed": isPlayCoverInstalled(),
        "macos_version": osVerStr,
        "protocol": "onix-ios-window-v1",
        "instructions": permissionInstructions(screenRecording: screenGranted, accessibility: axGranted)
    ]
    printJSON(report)
}

// MARK: - Mach-O Linked Framework Inspection (Pure Swift, Zero Subprocess)

func inspectMachOLinkedDylibs(binaryPath: String) -> [String] {
    guard let fh = FileHandle(forReadingAtPath: binaryPath) else { return [] }
    defer { try? fh.close() }

    // Read up to 256 KiB from start (or slice offset) which covers Mach-O headers + load commands.
    func readSlice(offset: UInt64) -> [String] {
        do {
            try fh.seek(toOffset: offset)
            guard let chunk = try fh.read(upToCount: 262_144), chunk.count >= MemoryLayout<mach_header_64>.size else {
                return []
            }
            return chunk.withUnsafeBytes { raw -> [String] in
                guard let base = raw.baseAddress else { return [] }
                let magic = base.loadUnaligned(as: UInt32.self)
                let is64 = (magic == MH_MAGIC_64)
                let is32 = (magic == MH_MAGIC)
                guard is64 || is32 else { return [] }

                let ncmds: UInt32
                var cursor: Int
                if is64 {
                    let hdr = base.loadUnaligned(as: mach_header_64.self)
                    ncmds = hdr.ncmds
                    cursor = MemoryLayout<mach_header_64>.size
                } else {
                    let hdr = base.loadUnaligned(as: mach_header.self)
                    ncmds = hdr.ncmds
                    cursor = MemoryLayout<mach_header>.size
                }

                var dylibs: [String] = []
                let dylibCmds: Set<UInt32> = [
                    UInt32(LC_LOAD_DYLIB),
                    UInt32(LC_LOAD_WEAK_DYLIB),
                    UInt32(LC_REEXPORT_DYLIB),
                    UInt32(LC_LAZY_LOAD_DYLIB),
                    UInt32(LC_LOAD_UPWARD_DYLIB)
                ]

                for _ in 0..<ncmds {
                    if cursor + MemoryLayout<load_command>.size > raw.count { break }
                    let lc = base.advanced(by: cursor).loadUnaligned(as: load_command.self)
                    let cmdSize = Int(lc.cmdsize)
                    if cmdSize < MemoryLayout<load_command>.size || cursor + cmdSize > raw.count { break }

                    if dylibCmds.contains(lc.cmd), cmdSize >= MemoryLayout<dylib_command>.size {
                        let dylibCmd = base.advanced(by: cursor).loadUnaligned(as: dylib_command.self)
                        let strOff = Int(dylibCmd.dylib.name.offset)
                        if strOff < cmdSize {
                            let strStart = cursor + strOff
                            let maxLen = cmdSize - strOff
                            let slicePtr = base.advanced(by: strStart).assumingMemoryBound(to: UInt8.self)
                            var len = 0
                            while len < maxLen && slicePtr[len] != 0 {
                                len += 1
                            }
                            if len > 0 {
                                let bytes = UnsafeBufferPointer(start: slicePtr, count: len)
                                if let s = String(bytes: bytes, encoding: .utf8) {
                                    dylibs.append(s)
                                }
                            }
                        }
                    }
                    cursor += cmdSize
                }
                return dylibs
            }
        } catch {
            return []
        }
    }

    guard let headerData = try? fh.read(upToCount: 4096), headerData.count >= 8 else { return [] }
    let firstMagic = headerData.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }

    if firstMagic == MH_MAGIC_64 || firstMagic == MH_MAGIC {
        return readSlice(offset: 0)
    } else if firstMagic == FAT_MAGIC || firstMagic == FAT_CIGAM {
        let isSwapped = (firstMagic == FAT_CIGAM)
        let nfat = headerData.withUnsafeBytes { raw -> UInt32 in
            let v = raw.loadUnaligned(fromByteOffset: 4, as: UInt32.self)
            return isSwapped ? v.byteSwapped : v
        }
        var preferredOffset: UInt64?
        var fallbackOffset: UInt64?
        let archSize = MemoryLayout<fat_arch>.size
        for i in 0..<Int(min(nfat, 16)) {
            let off = 8 + i * archSize
            if off + archSize > headerData.count { break }
            let arch = headerData.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: off, as: fat_arch.self) }
            let cpu = isSwapped ? arch.cputype.byteSwapped : arch.cputype
            let sliceOff = UInt64(isSwapped ? arch.offset.byteSwapped : arch.offset)
            if fallbackOffset == nil { fallbackOffset = sliceOff }
            if cpu == CPU_TYPE_ARM64 {
                preferredOffset = sliceOff
                break
            }
        }
        if let target = preferredOffset ?? fallbackOffset {
            return readSlice(offset: target)
        }
    }
    return []
}

// MARK: - App Discovery (`list-apps`)

func inspectAppBundle(appPath: String) -> [String: Any]? {
    let fm = FileManager.default
    let resolvedPath = (appPath as NSString).resolvingSymlinksInPath

    var isDir: ObjCBool = false
    guard fm.fileExists(atPath: resolvedPath, isDirectory: &isDir), isDir.boolValue else {
        return nil
    }

    var reasons: [String] = []
    var kind = "macos"

    let wrappedBundlePath = "\(resolvedPath)/WrappedBundle"
    let hasWrappedBundle = fm.fileExists(atPath: wrappedBundlePath)
    if hasWrappedBundle {
        reasons.append("bundle:WrappedBundle")
        kind = "ios_wrapped"
    }

    if appPath.contains("io.playcover.PlayCover") || fm.fileExists(atPath: "\(resolvedPath)/Frameworks/PlayTools.framework") {
        reasons.append("bundle:PlayCover")
        kind = "playcover"
    }

    let plistCandidates = [
        "\(resolvedPath)/Contents/Info.plist",
        "\(wrappedBundlePath)/Info.plist",
        "\(resolvedPath)/Info.plist"
    ]
    var plist: [String: Any] = [:]
    var plistDir = "\(resolvedPath)/Contents"
    for cand in plistCandidates {
        if fm.fileExists(atPath: cand),
           let data = fm.contents(atPath: cand),
           let obj = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil) as? [String: Any] {
            plist = obj
            plistDir = (cand as NSString).deletingLastPathComponent
            break
        }
    }

    let fallbackName = ((appPath as NSString).lastPathComponent as NSString).deletingPathExtension
    let bundleId = (plist["CFBundleIdentifier"] as? String) ?? ""
    let displayName = (plist["CFBundleDisplayName"] as? String)
        ?? (plist["CFBundleName"] as? String)
        ?? fallbackName

    if (plist["LSRequiresIPhoneOS"] as? Bool) == true {
        reasons.append("plist:LSRequiresIPhoneOS")
        if kind == "macos" { kind = "ios_wrapped" }
    }
    if let platform = plist["DTPlatformName"] as? String, platform.lowercased().contains("iphone") {
        reasons.append("plist:DTPlatformName=\(platform)")
        if kind == "macos" { kind = "ios_wrapped" }
    }
    if let platforms = plist["CFBundleSupportedPlatforms"] as? [String],
       platforms.contains(where: { $0.lowercased().contains("iphone") }) {
        reasons.append("plist:CFBundleSupportedPlatforms=iPhoneOS")
        if kind == "macos" { kind = "ios_wrapped" }
    }
    if let families = plist["UIDeviceFamily"] as? [Int] {
        if families.contains(6) {
            reasons.append("plist:UIDeviceFamily=6(UIKitForMac)")
            if kind == "macos" { kind = "catalyst" }
        } else if families.contains(1) || families.contains(2) {
            reasons.append("plist:UIDeviceFamily=\(families)")
            if kind == "macos" { kind = "catalyst" }
        }
    }

    if let execName = plist["CFBundleExecutable"] as? String {
        let binCandidates = [
            "\(plistDir)/MacOS/\(execName)",
            "\(plistDir)/\(execName)",
            "\(resolvedPath)/Contents/MacOS/\(execName)"
        ]
        for binPath in binCandidates {
            if fm.fileExists(atPath: binPath) {
                let dylibs = inspectMachOLinkedDylibs(binaryPath: binPath)
                let matched = dylibs.filter {
                    $0.contains("/System/iOSSupport/") ||
                    $0.contains("/UIKit.framework/") ||
                    $0.contains("/UIKitCore.framework/") ||
                    $0.contains("/UIKitMacHelper.framework/") ||
                    $0.contains("/PlayTools.framework/")
                }
                if !matched.isEmpty {
                    let shortNames = Set(matched.map { ($0 as NSString).lastPathComponent }).sorted()
                    reasons.append("linked:\(shortNames.joined(separator: ","))")
                    if kind == "macos" { kind = "catalyst" }
                }
                break
            }
        }
    }

    let isIosOrCatalyst = !reasons.isEmpty
    return [
        "bundle_id": bundleId,
        "name": displayName,
        "path": appPath,
        "is_ios_or_catalyst": isIosOrCatalyst,
        "kind": kind,
        "detection_reasons": reasons
    ]
}

func runListApps(onlyIOS: Bool) {
    let fm = FileManager.default
    let home = fm.homeDirectoryForCurrentUser.path
    let searchDirs = [
        "/Applications",
        "\(home)/Applications",
        "/System/Applications",
        "\(home)/Library/Containers/io.playcover.PlayCover/Applications"
    ]

    var apps: [[String: Any]] = []
    var seenPaths = Set<String>()

    for dir in searchDirs {
        guard let entries = try? fm.contentsOfDirectory(atPath: dir) else { continue }
        for entry in entries.sorted() where entry.hasSuffix(".app") {
            let fullPath = "\(dir)/\(entry)"
            if seenPaths.contains(fullPath) { continue }
            seenPaths.insert(fullPath)
            if let info = inspectAppBundle(appPath: fullPath) {
                if onlyIOS && (info["is_ios_or_catalyst"] as? Bool) != true {
                    continue
                }
                apps.append(info)
            }
        }
    }

    apps.sort { a, b in
        let aIos = (a["is_ios_or_catalyst"] as? Bool) ?? false
        let bIos = (b["is_ios_or_catalyst"] as? Bool) ?? false
        if aIos != bIos { return aIos && !bIos }
        return ((a["name"] as? String) ?? "") < ((b["name"] as? String) ?? "")
    }
    printJSON(apps)
}

// MARK: - Live Window Enumeration (`list-windows`)

struct WindowInfoItem {
    let windowId: UInt32
    let pid: Int32
    let bundleId: String
    let owner: String
    let title: String
    let bounds: CGRect
    let layer: Int
    let onscreen: Bool

    func toDict() -> [String: Any] {
        return [
            "window_id": windowId,
            "pid": pid,
            "bundle_id": bundleId,
            "owner": owner,
            "title": title,
            "bounds": [
                "x": bounds.origin.x,
                "y": bounds.origin.y,
                "width": bounds.size.width,
                "height": bounds.size.height
            ],
            "layer": layer,
            "onscreen": onscreen
        ]
    }
}

func queryLiveWindows(bundleIdFilter: String? = nil, includeOffscreen: Bool = false) -> [WindowInfoItem] {
    let options: CGWindowListOption = includeOffscreen
        ? [.excludeDesktopElements]
        : [.optionOnScreenOnly, .excludeDesktopElements]

    guard let rawList = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
        return []
    }

    var pidBundleCache: [Int32: String] = [:]
    var items: [WindowInfoItem] = []

    for entry in rawList {
        guard let wid = (entry[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
              let pid = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value else {
            continue
        }
        let layer = (entry[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0
        if layer != 0 { continue }

        var bounds = CGRect.zero
        if let boundsDict = entry[kCGWindowBounds as String] as? NSDictionary {
            _ = CGRectMakeWithDictionaryRepresentation(boundsDict, &bounds)
        }
        if bounds.size.width < 2 || bounds.size.height < 2 { continue }

        let owner = (entry[kCGWindowOwnerName as String] as? String) ?? ""
        let title = (entry[kCGWindowName as String] as? String) ?? ""
        let onscreen = (entry[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false

        let bundleId: String
        if let cached = pidBundleCache[pid] {
            bundleId = cached
        } else {
            let bid = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier ?? ""
            pidBundleCache[pid] = bid
            bundleId = bid
        }

        if let filter = bundleIdFilter, bundleId != filter {
            continue
        }

        items.append(WindowInfoItem(
            windowId: wid,
            pid: pid,
            bundleId: bundleId,
            owner: owner,
            title: title,
            bounds: bounds,
            layer: layer,
            onscreen: onscreen
        ))
    }

    return items
}

func queryWindowBounds(windowId: UInt32) -> CGRect? {
    guard let list = CGWindowListCopyWindowInfo([.optionIncludingWindow], windowId) as? [[String: Any]],
          let first = list.first,
          let boundsDict = first[kCGWindowBounds as String] as? NSDictionary else {
        return nil
    }
    var rect = CGRect.zero
    guard CGRectMakeWithDictionaryRepresentation(boundsDict, &rect) else { return nil }
    return rect
}

func runListWindows(bundleIdFilter: String?, includeOffscreen: Bool) {
    let items = queryLiveWindows(bundleIdFilter: bundleIdFilter, includeOffscreen: includeOffscreen)
    printJSON(items.map { $0.toDict() })
}

// MARK: - BGRA -> JPEG Encoder (ImageIO, zero external deps)

func encodeBGRAToJPEG(bgraBytes: Data, width: Int, height: Int, bytesPerRow: Int, quality: Double) -> Data? {
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGBitmapInfo.byteOrder32Little.union(CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue))

    guard let provider = CGDataProvider(data: bgraBytes as CFData),
          let cgImage = CGImage(
              width: width,
              height: height,
              bitsPerComponent: 8,
              bitsPerPixel: 32,
              bytesPerRow: bytesPerRow,
              space: colorSpace,
              bitmapInfo: bitmapInfo,
              provider: provider,
              decode: nil,
              shouldInterpolate: false,
              intent: .defaultIntent
          ) else {
        return nil
    }

    let mutableData = NSMutableData()
    guard let dest = CGImageDestinationCreateWithData(mutableData, UTType.jpeg.identifier as CFString, 1, nil) else {
        return nil
    }
    let options: [CFString: Any] = [
        kCGImageDestinationLossyCompressionQuality: max(0.1, min(1.0, quality))
    ]
    CGImageDestinationAddImage(dest, cgImage, options as CFDictionary)
    guard CGImageDestinationFinalize(dest) else {
        return nil
    }
    return mutableData as Data
}

// MARK: - Concurrent Stdin NDJSON Input Reader & CGEvent Injector

final class InputController: @unchecked Sendable {
    private let synthetic: Bool
    private let targetWindowId: UInt32
    private let targetPid: Int32
    private let writer: FrameWriter
    private let onQuit: () -> Void
    private let onResize: ((Int, Int) -> Void)?
    private let onSyntheticPointer: ((Double, Double, Bool) -> Void)?

    private let stateLock = NSLock()
    private var warnedNoAccessibility = false
    private var leftButtonDown = false
    private var cachedBounds: CGRect = .zero
    private var cachedBoundsTime: TimeInterval = 0
    private var receivedCount: Int = 0

    var inputsReceived: Int {
        stateLock.lock()
        defer { stateLock.unlock() }
        return receivedCount
    }

    init(
        synthetic: Bool,
        targetWindowId: UInt32,
        targetPid: Int32,
        writer: FrameWriter,
        onQuit: @escaping () -> Void,
        onResize: ((Int, Int) -> Void)? = nil,
        onSyntheticPointer: ((Double, Double, Bool) -> Void)? = nil
    ) {
        self.synthetic = synthetic
        self.targetWindowId = targetWindowId
        self.targetPid = targetPid
        self.writer = writer
        self.onQuit = onQuit
        self.onResize = onResize
        self.onSyntheticPointer = onSyntheticPointer
    }

    func startReadingStdin() {
        DispatchQueue.global(qos: .userInteractive).async { [weak self] in
            guard let self = self else { return }
            var pending = Data()
            var readBuf = [UInt8](repeating: 0, count: 4096)

            while true {
                let n = Darwin.read(STDIN_FILENO, &readBuf, readBuf.count)
                if n > 0 {
                    pending.append(contentsOf: readBuf[0..<n])
                    while let nlIdx = pending.firstIndex(of: 0x0A) {
                        let lineData = pending.subdata(in: pending.startIndex..<nlIdx)
                        pending.removeSubrange(pending.startIndex...nlIdx)
                        if !lineData.isEmpty {
                            self.handleLine(lineData)
                        }
                    }
                } else if n < 0 && errno == EINTR {
                    continue
                } else {
                    // EOF or read error: process any trailing partial line, then stop reading stdin
                    // without tearing down headless/non-interactive streams (e.g. `</dev/null`).
                    if !pending.isEmpty {
                        self.handleLine(pending)
                    }
                    break
                }
            }
        }
    }

    private func handleLine(_ data: Data) {
        guard let obj = try? JSONSerialization.jsonObject(with: data, options: []) as? [String: Any],
              let eventType = obj["type"] as? String else {
            return
        }

        stateLock.lock()
        receivedCount += 1
        stateLock.unlock()

        if eventType == "quit" {
            onQuit()
            return
        }

        if eventType == "resize" {
            let w = (obj["width"] as? NSNumber)?.intValue ?? 0
            let h = (obj["height"] as? NSNumber)?.intValue ?? 0
            if w >= 64 && h >= 64 {
                if synthetic {
                    onResize?(min(w, 4096), min(h, 4096))
                } else {
                    resizeLiveWindow(width: w, height: h)
                }
            }
            return
        }

        if synthetic {
            if eventType == "mouse_move" || eventType == "mouse_down" || eventType == "mouse_up" {
                let x = (obj["x"] as? NSNumber)?.doubleValue ?? 0.5
                let y = (obj["y"] as? NSNumber)?.doubleValue ?? 0.5
                onSyntheticPointer?(max(0.0, min(1.0, x)), max(0.0, min(1.0, y)), eventType == "mouse_down")
            }
            return
        }

        // Live macOS CGEvent injection requires Accessibility TCC. Never bypass.
        guard AXIsProcessTrusted() else {
            stateLock.lock()
            let shouldWarn = !warnedNoAccessibility
            warnedNoAccessibility = true
            stateLock.unlock()
            if shouldWarn {
                let msg = "Accessibility TCC not granted; ignoring input events. Enable Accessibility in System Settings -> Privacy & Security -> Accessibility."
                logStderr(msg)
                writer.writeMetaJSON([
                    "event": "warning",
                    "code": "accessibility_not_granted",
                    "message": msg
                ])
            }
            return
        }

        injectLiveEvent(type: eventType, payload: obj)
    }

    private func currentWindowBounds() -> CGRect? {
        let now = ProcessInfo.processInfo.systemUptime
        stateLock.lock()
        let cached = cachedBounds
        let age = now - cachedBoundsTime
        stateLock.unlock()

        if age < 0.1 && cached.width > 0 && cached.height > 0 {
            return cached
        }
        guard let fresh = queryWindowBounds(windowId: targetWindowId),
              fresh.width > 0, fresh.height > 0 else {
            return cached.width > 0 ? cached : nil
        }
        stateLock.lock()
        cachedBounds = fresh
        cachedBoundsTime = now
        stateLock.unlock()
        return fresh
    }

    private func resizeLiveWindow(width: Int, height: Int) {
        guard AXIsProcessTrusted(), targetPid > 0 else { return }
        let appElem = AXUIElementCreateApplication(targetPid)
        var windowsRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(appElem, kAXWindowsAttribute as CFString, &windowsRef) == .success,
              let windows = windowsRef as? [AXUIElement],
              let mainWin = windows.first else {
            return
        }
        var size = CGSize(width: CGFloat(width), height: CGFloat(height))
        if let val = AXValueCreate(.cgSize, &size) {
            _ = AXUIElementSetAttributeValue(mainWin, kAXSizeAttribute as CFString, val)
        }
        onResize?(width, height)
    }

    private func mapNormalizedPoint(_ payload: [String: Any]) -> CGPoint? {
        guard let bounds = currentWindowBounds() else { return nil }
        let nx = max(0.0, min(1.0, (payload["x"] as? NSNumber)?.doubleValue ?? 0.5))
        let ny = max(0.0, min(1.0, (payload["y"] as? NSNumber)?.doubleValue ?? 0.5))
        return CGPoint(
            x: bounds.origin.x + nx * bounds.size.width,
            y: bounds.origin.y + ny * bounds.size.height
        )
    }

    private func cgModifiers(from mods: Int) -> CGEventFlags {
        var flags: CGEventFlags = []
        if (mods & 1) != 0 { flags.insert(.maskShift) }
        if (mods & 2) != 0 { flags.insert(.maskControl) }
        if (mods & 4) != 0 { flags.insert(.maskAlternate) }
        if (mods & 8) != 0 { flags.insert(.maskCommand) }
        return flags
    }

    private func injectLiveEvent(type: String, payload: [String: Any]) {
        switch type {
        case "mouse_move":
            guard let pt = mapNormalizedPoint(payload) else { return }
            stateLock.lock()
            let dragging = leftButtonDown
            stateLock.unlock()
            let evType: CGEventType = dragging ? .leftMouseDragged : .mouseMoved
            if let ev = CGEvent(mouseEventSource: nil, mouseType: evType, mouseCursorPosition: pt, mouseButton: .left) {
                ev.post(tap: .cghidEventTap)
            }

        case "mouse_down":
            guard let pt = mapNormalizedPoint(payload) else { return }
            if targetPid > 0 {
                if #available(macOS 14.0, *) {
                    NSRunningApplication(processIdentifier: targetPid)?.activate()
                } else {
                    NSRunningApplication(processIdentifier: targetPid)?.activate(options: [])
                }
            }
            let button = (payload["button"] as? NSNumber)?.intValue ?? 1
            // Protocol convention (#20): 1=left, 2=middle, 3=right (matches SDL2)
            let (evType, cgBtn): (CGEventType, CGMouseButton) = {
                switch button {
                case 2: return (.otherMouseDown, .center)
                case 3: return (.rightMouseDown, .right)
                default: return (.leftMouseDown, .left)
                }
            }()
            if button == 1 {
                stateLock.lock()
                leftButtonDown = true
                stateLock.unlock()
            }
            if let ev = CGEvent(mouseEventSource: nil, mouseType: evType, mouseCursorPosition: pt, mouseButton: cgBtn) {
                ev.post(tap: .cghidEventTap)
            }

        case "mouse_up":
            guard let pt = mapNormalizedPoint(payload) else { return }
            let button = (payload["button"] as? NSNumber)?.intValue ?? 1
            let (evType, cgBtn): (CGEventType, CGMouseButton) = {
                switch button {
                case 2: return (.otherMouseUp, .center)
                case 3: return (.rightMouseUp, .right)
                default: return (.leftMouseUp, .left)
                }
            }()
            if button == 1 {
                stateLock.lock()
                leftButtonDown = false
                stateLock.unlock()
            }
            if let ev = CGEvent(mouseEventSource: nil, mouseType: evType, mouseCursorPosition: pt, mouseButton: cgBtn) {
                ev.post(tap: .cghidEventTap)
            }

        case "scroll":
            if let pt = mapNormalizedPoint(payload),
               let moveEv = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left) {
                moveEv.post(tap: .cghidEventTap)
            }
            let dx = (payload["dx"] as? NSNumber)?.doubleValue ?? 0.0
            let dy = (payload["dy"] as? NSNumber)?.doubleValue ?? 0.0
            let wheelY = Int32((dy * 24.0).rounded())
            let wheelX = Int32((dx * 24.0).rounded())
            if let ev = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: wheelY, wheel2: wheelX, wheel3: 0) {
                ev.post(tap: .cghidEventTap)
            }

        case "key_down", "key_up":
            let isDown = (type == "key_down")
            let keycode = UInt16((payload["keycode"] as? NSNumber)?.intValue ?? 0)
            let mods = (payload["mods"] as? NSNumber)?.intValue ?? 0
            if let ev = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(keycode), keyDown: isDown) {
                ev.flags = cgModifiers(from: mods)
                if isDown, keycode == 0, let text = payload["text"] as? String, !text.isEmpty {
                    let utf16 = Array(text.utf16)
                    ev.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: utf16)
                }
                ev.post(tap: .cghidEventTap)
            }

        case "text":
            guard let text = payload["text"] as? String, !text.isEmpty else { return }
            let utf16 = Array(text.utf16)
            if let down = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true),
               let up = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: false) {
                down.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: utf16)
                up.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: utf16)
                down.post(tap: .cghidEventTap)
                up.post(tap: .cghidEventTap)
            }

        default:
            break
        }
    }
}

// MARK: - Synthetic Frame Generator (`--synthetic-test`)

func renderSyntheticBGRA(width: Int, height: Int, frameIndex: Int, cursorX: Double, cursorY: Double, pressed: Bool) -> Data {
    let byteCount = width * height * 4
    var buf = Data(count: byteCount)
    let phase = (frameIndex * 7) % 256
    let barY = (frameIndex * 9) % max(1, height)
    let cx = Int(cursorX * Double(width - 1))
    let cy = Int(cursorY * Double(height - 1))

    buf.withUnsafeMutableBytes { raw in
        guard let ptr = raw.bindMemory(to: UInt8.self).baseAddress else { return }
        for y in 0..<height {
            let rowOff = y * width * 4
            let isBorderY = (y < 4 || y >= height - 4)
            let isScanBar = abs(y - barY) < 6
            let gBase = UInt8((y * 255) / max(1, height - 1))
            for x in 0..<width {
                let off = rowOff + x * 4
                let isBorderX = (x < 4 || x >= width - 4)
                let dx = x - cx
                let dy = y - cy
                let inCursor = (dx * dx + dy * dy) <= (pressed ? 144 : 64)

                var b: UInt8
                var g: UInt8
                var r: UInt8
                if inCursor {
                    b = pressed ? 60 : 255
                    g = pressed ? 60 : 255
                    r = 255
                } else if isBorderX || isBorderY {
                    b = 255
                    g = 190
                    r = 40
                } else if isScanBar {
                    b = 240
                    g = 240
                    r = 240
                } else {
                    r = UInt8((x * 255) / max(1, width - 1))
                    g = gBase
                    b = UInt8((phase + (x + y) / 4) & 0xFF)
                }
                ptr[off + 0] = b
                ptr[off + 1] = g
                ptr[off + 2] = r
                ptr[off + 3] = 255
            }
        }
    }
    return buf
}

// MARK: - ScreenCaptureKit Per-Window Delegate

@available(macOS 12.3, *)
final class WindowStreamOutput: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let writer: FrameWriter
    private let format: FrameFormat
    private let jpegQuality: Double
    private let maxFrames: Int
    private let onComplete: (String) -> Void
    private let lock = NSLock()
    private var framesSent = 0
    private var stopped = false

    var totalFramesSent: Int {
        lock.lock()
        defer { lock.unlock() }
        return framesSent
    }

    init(writer: FrameWriter, format: FrameFormat, jpegQuality: Double, maxFrames: Int, onComplete: @escaping (String) -> Void) {
        self.writer = writer
        self.format = format
        self.jpegQuality = jpegQuality
        self.maxFrames = maxFrames
        self.onComplete = onComplete
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        triggerStop("stream_error: \(error.localizedDescription)")
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen else { return }

        lock.lock()
        if stopped {
            lock.unlock()
            return
        }
        lock.unlock()

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
           let first = attachments.first,
           let statusRaw = first[.status] as? Int,
           let status = SCFrameStatus(rawValue: statusRaw),
           status != .complete {
            return
        }

        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }

        guard let baseAddress = CVPixelBufferGetBaseAddress(pixelBuffer) else { return }
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        let bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer)
        guard width > 0, height > 0 else { return }

        let ok: Bool
        switch format {
        case .bgra:
            let tightRowBytes = width * 4
            let payload: Data
            if bytesPerRow == tightRowBytes {
                payload = Data(bytes: baseAddress, count: tightRowBytes * height)
            } else {
                var packed = Data(count: tightRowBytes * height)
                packed.withUnsafeMutableBytes { dstRaw in
                    guard let dst = dstRaw.baseAddress else { return }
                    for y in 0..<height {
                        memcpy(
                            dst.advanced(by: y * tightRowBytes),
                            baseAddress.advanced(by: y * bytesPerRow),
                            tightRowBytes
                        )
                    }
                }
                payload = packed
            }
            ok = writer.writeFrame(type: .frameBGRA, width: UInt32(width), height: UInt32(height), payload: payload)

        case .jpeg:
            let rawData = Data(bytes: baseAddress, count: bytesPerRow * height)
            guard let jpeg = encodeBGRAToJPEG(
                bgraBytes: rawData,
                width: width,
                height: height,
                bytesPerRow: bytesPerRow,
                quality: jpegQuality
            ) else {
                return
            }
            ok = writer.writeFrame(type: .frameJPEG, width: UInt32(width), height: UInt32(height), payload: jpeg)
        }

        if !ok {
            triggerStop("stdout_closed")
            return
        }

        lock.lock()
        framesSent += 1
        let reachedMax = (maxFrames > 0 && framesSent >= maxFrames)
        lock.unlock()

        if reachedMax {
            triggerStop("max_frames_reached")
        }
    }

    private func triggerStop(_ reason: String) {
        lock.lock()
        if stopped {
            lock.unlock()
            return
        }
        stopped = true
        lock.unlock()
        onComplete(reason)
    }
}

// MARK: - App Launch & Window Resolution

func bundleIdForAppPath(_ appPath: String) -> String? {
    let resolved = (appPath as NSString).resolvingSymlinksInPath
    let candidates = [
        "\(resolved)/Contents/Info.plist",
        "\(resolved)/WrappedBundle/Info.plist",
        "\(resolved)/Info.plist"
    ]
    for cand in candidates {
        if let data = FileManager.default.contents(atPath: cand),
           let plist = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil) as? [String: Any],
           let bid = plist["CFBundleIdentifier"] as? String {
            return bid
        }
    }
    return nil
}

func launchAppIfNeeded(bundleId: String?, appPath: String?) -> Bool {
    if let bid = bundleId {
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: bid)
        if !running.isEmpty {
            return true
        }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        proc.arguments = ["-b", bid]
        do {
            try proc.run()
            proc.waitUntilExit()
            return proc.terminationStatus == 0
        } catch {
            logStderr("Failed to run open -b \(bid): \(error)")
            return false
        }
    }
    if let path = appPath {
        if let bid = bundleIdForAppPath(path),
           !NSRunningApplication.runningApplications(withBundleIdentifier: bid).isEmpty {
            return true
        }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        proc.arguments = ["-a", path]
        do {
            try proc.run()
            proc.waitUntilExit()
            return proc.terminationStatus == 0
        } catch {
            logStderr("Failed to run open -a \(path): \(error)")
            return false
        }
    }
    return false
}

func pickMainWindow(from windows: [WindowInfoItem]) -> WindowInfoItem? {
    return windows.max { a, b in
        (a.bounds.width * a.bounds.height) < (b.bounds.width * b.bounds.height)
    }
}

func resolveOrLaunchWindow(bundleId: String?, appPath: String?, explicitWindowId: UInt32?, allowLaunch: Bool) -> WindowInfoItem? {
    if let wid = explicitWindowId {
        let all = queryLiveWindows(includeOffscreen: true)
        return all.first { $0.windowId == wid }
    }

    let effectiveBundleId = bundleId ?? appPath.flatMap { bundleIdForAppPath($0) }
    guard let targetBid = effectiveBundleId, !targetBid.isEmpty else {
        return nil
    }

    if let existing = pickMainWindow(from: queryLiveWindows(bundleIdFilter: targetBid)) {
        return existing
    }

    guard allowLaunch else { return nil }
    guard launchAppIfNeeded(bundleId: bundleId, appPath: appPath) else {
        return nil
    }

    // Wait up to 10 seconds for main window to appear.
    let deadline = Date().addingTimeInterval(10.0)
    while Date() < deadline {
        let wins = queryLiveWindows(bundleIdFilter: targetBid)
            .filter { $0.bounds.width >= 40 && $0.bounds.height >= 40 }
        if let main = pickMainWindow(from: wins) {
            return main
        }
        Thread.sleep(forTimeInterval: 0.2)
    }
    return nil
}

// MARK: - Stream Subcommand

struct StreamOptions {
    var bundleId: String?
    var appPath: String?
    var windowId: UInt32?
    var fps: Int = 30
    var scale: Double = 1.0
    var format: FrameFormat = .bgra
    var jpegQuality: Double = 0.8
    var syntheticTest: Bool = false
    var syntheticWidth: Int = 430
    var syntheticHeight: Int = 932
    var maxFrames: Int = 0
}

final class SignalStopBox: @unchecked Sendable {
    static let shared = SignalStopBox()
    private let lock = NSLock()
    private var stopFlag = false
    private var stopReason = "signal"

    func requestStop(reason: String) {
        lock.lock()
        stopFlag = true
        stopReason = reason
        lock.unlock()
    }

    var shouldStop: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopFlag
    }

    var reason: String {
        lock.lock()
        defer { lock.unlock() }
        return stopReason
    }
}

func installSignalHandlers() {
    signal(SIGPIPE, SIG_IGN)
    signal(SIGINT) { _ in SignalStopBox.shared.requestStop(reason: "sigint") }
    signal(SIGTERM) { _ in SignalStopBox.shared.requestStop(reason: "sigterm") }
}

final class SyntheticState: @unchecked Sendable {
    private let lock = NSLock()
    private var width: Int
    private var height: Int
    private var cursorX: Double = 0.5
    private var cursorY: Double = 0.5
    private var cursorPressed: Bool = false

    init(width: Int, height: Int) {
        self.width = width
        self.height = height
    }

    func setSize(width: Int, height: Int) {
        lock.lock()
        self.width = width
        self.height = height
        lock.unlock()
    }

    func setPointer(x: Double, y: Double, pressed: Bool) {
        lock.lock()
        self.cursorX = x
        self.cursorY = y
        self.cursorPressed = pressed
        lock.unlock()
    }

    func snapshot() -> (Int, Int, Double, Double, Bool) {
        lock.lock()
        defer { lock.unlock() }
        return (width, height, cursorX, cursorY, cursorPressed)
    }
}

func runSyntheticStream(opts: StreamOptions) async {
    installSignalHandlers()
    let writer = FrameWriter()
    let synthState = SyntheticState(width: opts.syntheticWidth, height: opts.syntheticHeight)

    let inputCtrl = InputController(
        synthetic: true,
        targetWindowId: 0,
        targetPid: 0,
        writer: writer,
        onQuit: {
            SignalStopBox.shared.requestStop(reason: "client_quit")
        },
        onResize: { w, h in
            synthState.setSize(width: w, height: h)
        },
        onSyntheticPointer: { x, y, down in
            synthState.setPointer(x: x, y: y, pressed: down)
        }
    )
    inputCtrl.startReadingStdin()

    let initSnap = synthState.snapshot()
    _ = writer.writeMetaJSON([
        "event": "ready",
        "protocol": "onix-ios-window-v1",
        "synthetic": true,
        "window_id": 0,
        "bundle_id": opts.bundleId ?? "org.onixos.synthetic-test",
        "owner": "onix-ios-window-host",
        "title": "OnixOS iOS Window Bridge (Synthetic)",
        "width": initSnap.0,
        "height": initSnap.1,
        "format": opts.format.rawValue,
        "fps": opts.fps,
        "screen_recording_granted": false,
        "accessibility_granted": false
    ])

    let frameIntervalNs = UInt64(1_000_000_000 / max(1, opts.fps))
    var frameIdx = 0

    while !SignalStopBox.shared.shouldStop && !writer.isClosed {
        if opts.maxFrames > 0 && frameIdx >= opts.maxFrames {
            SignalStopBox.shared.requestStop(reason: "max_frames_reached")
            break
        }

        let (curW, curH, curX, curY, curDown) = synthState.snapshot()

        let bgra = renderSyntheticBGRA(
            width: curW,
            height: curH,
            frameIndex: frameIdx,
            cursorX: curX,
            cursorY: curY,
            pressed: curDown
        )

        let ok: Bool
        switch opts.format {
        case .bgra:
            ok = writer.writeFrame(type: .frameBGRA, width: UInt32(curW), height: UInt32(curH), payload: bgra)
        case .jpeg:
            guard let jpeg = encodeBGRAToJPEG(
                bgraBytes: bgra,
                width: curW,
                height: curH,
                bytesPerRow: curW * 4,
                quality: opts.jpegQuality
            ) else {
                logStderr("JPEG encoding failed for synthetic frame")
                exit(1)
            }
            ok = writer.writeFrame(type: .frameJPEG, width: UInt32(curW), height: UInt32(curH), payload: jpeg)
        }

        if !ok {
            SignalStopBox.shared.requestStop(reason: "stdout_closed")
            break
        }

        frameIdx += 1
        if opts.maxFrames > 0 && frameIdx >= opts.maxFrames {
            SignalStopBox.shared.requestStop(reason: "max_frames_reached")
            break
        }

        try? await Task.sleep(nanoseconds: frameIntervalNs)
    }

    if !writer.isClosed {
        _ = writer.writeMetaJSON([
            "event": "closed",
            "reason": SignalStopBox.shared.reason,
            "synthetic": true,
            "frames_sent": frameIdx,
            "inputs_received": inputCtrl.inputsReceived
        ])
    }
}

@available(macOS 12.3, *)
func runLiveStream(opts: StreamOptions) async {
    installSignalHandlers()
    let writer = FrameWriter()

    let screenGranted = CGPreflightScreenCaptureAccess()
    let axGranted = AXIsProcessTrusted()

    // Never bypass TCC. If Screen Recording is not granted, emit a structured META_JSON error
    // with exact user instructions and exit cleanly (without invoking SCShareableContent which
    // could block on a headless/SSH TCC prompt).
    if !screenGranted {
        let existingWin = resolveOrLaunchWindow(
            bundleId: opts.bundleId,
            appPath: opts.appPath,
            explicitWindowId: opts.windowId,
            allowLaunch: false
        )
        var errMeta: [String: Any] = [
            "event": "error",
            "code": "screen_recording_not_granted",
            "protocol": "onix-ios-window-v1",
            "screen_recording_granted": false,
            "accessibility_granted": axGranted,
            "gui_session_active": isGuiSessionActive(),
            "message": "macOS Screen Recording TCC permission is not granted for this session. Single-window ScreenCaptureKit capture requires Screen Recording permission.",
            "instructions": permissionInstructions(screenRecording: false, accessibility: axGranted),
            "hint": "Grant permission in System Settings -> Privacy & Security -> Screen & System Audio Recording, or test the wire pipeline with --synthetic-test."
        ]
        if let w = existingWin {
            errMeta["resolved_window"] = w.toDict()
        }
        _ = writer.writeMetaJSON(errMeta)
        logStderr("Screen Recording TCC permission not granted (CGPreflightScreenCaptureAccess == false).")
        exit(2)
    }

    guard let targetWin = resolveOrLaunchWindow(
        bundleId: opts.bundleId,
        appPath: opts.appPath,
        explicitWindowId: opts.windowId,
        allowLaunch: true
    ) else {
        _ = writer.writeMetaJSON([
            "event": "error",
            "code": "window_not_found",
            "message": "Could not find or launch a live window for the requested target."
        ])
        logStderr("Target window not found.")
        exit(3)
    }

    do {
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: false)
        guard let scWindow = content.windows.first(where: { $0.windowID == targetWin.windowId }) else {
            _ = writer.writeMetaJSON([
                "event": "error",
                "code": "scwindow_not_found",
                "window_id": targetWin.windowId,
                "message": "Window ID \(targetWin.windowId) was not visible to ScreenCaptureKit."
            ])
            logStderr("SCWindow \(targetWin.windowId) not found.")
            exit(4)
        }

        // Single-window filter: strictly captures ONLY this one app window (zero desktop leakage).
        let filter = SCContentFilter(desktopIndependentWindow: scWindow)

        let capW = max(2, Int((Double(scWindow.frame.width) * opts.scale).rounded()))
        let capH = max(2, Int((Double(scWindow.frame.height) * opts.scale).rounded()))

        let config = SCStreamConfiguration()
        config.pixelFormat = kCVPixelFormatType_32BGRA
        config.width = capW
        config.height = capH
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(1, opts.fps)))
        config.showsCursor = true
        config.scalesToFit = true
        config.queueDepth = 3

        let delegate = WindowStreamOutput(
            writer: writer,
            format: opts.format,
            jpegQuality: opts.jpegQuality,
            maxFrames: opts.maxFrames,
            onComplete: { reason in
                SignalStopBox.shared.requestStop(reason: reason)
            }
        )

        let stream = SCStream(filter: filter, configuration: config, delegate: delegate)
        let captureQueue = DispatchQueue(label: "org.onixos.ios-window-capture", qos: .userInteractive)
        try stream.addStreamOutput(delegate, type: .screen, sampleHandlerQueue: captureQueue)

        let inputCtrl = InputController(
            synthetic: false,
            targetWindowId: targetWin.windowId,
            targetPid: targetWin.pid,
            writer: writer,
            onQuit: {
                SignalStopBox.shared.requestStop(reason: "client_quit")
            },
            onResize: { newW, newH in
                let newCfg = SCStreamConfiguration()
                newCfg.pixelFormat = kCVPixelFormatType_32BGRA
                newCfg.width = max(2, Int((Double(newW) * opts.scale).rounded()))
                newCfg.height = max(2, Int((Double(newH) * opts.scale).rounded()))
                newCfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(1, opts.fps)))
                newCfg.showsCursor = true
                newCfg.scalesToFit = true
                newCfg.queueDepth = 3
                stream.updateConfiguration(newCfg) { err in
                    if let err = err {
                        logStderr("Failed to update SCStreamConfiguration on resize: \(err.localizedDescription)")
                    }
                }
            }
        )
        inputCtrl.startReadingStdin()

        _ = writer.writeMetaJSON([
            "event": "ready",
            "protocol": "onix-ios-window-v1",
            "synthetic": false,
            "window_id": targetWin.windowId,
            "pid": targetWin.pid,
            "bundle_id": targetWin.bundleId,
            "owner": targetWin.owner,
            "title": scWindow.title ?? targetWin.title,
            "width": capW,
            "height": capH,
            "format": opts.format.rawValue,
            "fps": opts.fps,
            "scale": opts.scale,
            "screen_recording_granted": true,
            "accessibility_granted": axGranted
        ])

        if !axGranted {
            _ = writer.writeMetaJSON([
                "event": "warning",
                "code": "accessibility_not_granted",
                "message": "Video streaming is active, but Accessibility TCC is not granted so mouse/keyboard injection is disabled.",
                "instructions": permissionInstructions(screenRecording: true, accessibility: false)
            ])
        }

        try await stream.startCapture()

        while !SignalStopBox.shared.shouldStop && !writer.isClosed {
            try? await Task.sleep(nanoseconds: 50_000_000)
        }

        try? await stream.stopCapture()

        if !writer.isClosed {
            _ = writer.writeMetaJSON([
                "event": "closed",
                "reason": SignalStopBox.shared.reason,
                "synthetic": false,
                "frames_sent": delegate.totalFramesSent,
                "inputs_received": inputCtrl.inputsReceived
            ])
        }
    } catch {
        _ = writer.writeMetaJSON([
            "event": "error",
            "code": "capture_failed",
            "message": error.localizedDescription
        ])
        logStderr("ScreenCaptureKit capture failed: \(error.localizedDescription)")
        exit(5)
    }
}

// MARK: - CLI Argument Parsing

func printUsage() {
    let usage = """
    onix-ios-window-host (protocol: onix-ios-window-v1)

    Subcommands:
      check-permissions
          Report TCC Screen Recording, Accessibility, GUI session, and /System/iOSSupport status as JSON.

      list-apps [--ios-only]
          Scan /Applications, ~/Applications, /System/Applications, and PlayCover apps; print JSON array.

      list-windows [--bundle-id <id>] [--all]
          Enumerate live windows via CGWindowListCopyWindowInfo; print JSON array.

      stream (--bundle-id <id> | --app <path> | --window-id <id> | --synthetic-test)
             [--fps 30] [--scale 1.0] [--format bgra|jpeg] [--jpeg-quality 0.8]
             [--width 430] [--height 932] [--frames N]
          Stream single-window frames (20-byte LE onix-ios-window-v1 header + payload) on stdout
          and accept newline-delimited JSON input events on stdin.
    """
    logStderr(usage)
}

@main
struct OnixIosWindowHostCLI {
    static func main() async {
        let args = Array(CommandLine.arguments.dropFirst())
        guard let subcmd = args.first else {
            printUsage()
            exit(1)
        }
        let rest = Array(args.dropFirst())

        switch subcmd {
        case "check-permissions":
            runCheckPermissions()

        case "list-apps":
            let onlyIOS = rest.contains("--ios-only")
            runListApps(onlyIOS: onlyIOS)

        case "list-windows":
            var bundleId: String?
            var includeAll = false
            var i = 0
            while i < rest.count {
                switch rest[i] {
                case "--bundle-id":
                    if i + 1 < rest.count { bundleId = rest[i + 1]; i += 2 } else { i += 1 }
                case "--all":
                    includeAll = true; i += 1
                default:
                    i += 1
                }
            }
            runListWindows(bundleIdFilter: bundleId, includeOffscreen: includeAll)

        case "stream":
            var opts = StreamOptions()
            var i = 0
            while i < rest.count {
                switch rest[i] {
                case "--bundle-id":
                    if i + 1 < rest.count { opts.bundleId = rest[i + 1]; i += 2 } else { i += 1 }
                case "--app":
                    if i + 1 < rest.count { opts.appPath = rest[i + 1]; i += 2 } else { i += 1 }
                case "--window-id":
                    if i + 1 < rest.count, let wid = UInt32(rest[i + 1]) { opts.windowId = wid; i += 2 } else { i += 1 }
                case "--fps":
                    if i + 1 < rest.count, let v = Int(rest[i + 1]) { opts.fps = max(1, min(120, v)); i += 2 } else { i += 1 }
                case "--scale":
                    if i + 1 < rest.count, let v = Double(rest[i + 1]) { opts.scale = max(0.25, min(2.0, v)); i += 2 } else { i += 1 }
                case "--format":
                    if i + 1 < rest.count, let f = FrameFormat(rawValue: rest[i + 1].lowercased()) { opts.format = f; i += 2 } else {
                        logStderr("Invalid --format (expected bgra or jpeg)")
                        exit(1)
                    }
                case "--jpeg-quality":
                    if i + 1 < rest.count, let v = Double(rest[i + 1]) { opts.jpegQuality = max(0.1, min(1.0, v)); i += 2 } else { i += 1 }
                case "--synthetic-test":
                    opts.syntheticTest = true; i += 1
                case "--width":
                    if i + 1 < rest.count, let v = Int(rest[i + 1]) { opts.syntheticWidth = max(64, min(4096, v)); i += 2 } else { i += 1 }
                case "--height":
                    if i + 1 < rest.count, let v = Int(rest[i + 1]) { opts.syntheticHeight = max(64, min(4096, v)); i += 2 } else { i += 1 }
                case "--frames":
                    if i + 1 < rest.count, let v = Int(rest[i + 1]) { opts.maxFrames = max(0, v); i += 2 } else { i += 1 }
                default:
                    logStderr("Unknown argument: \(rest[i])")
                    printUsage()
                    exit(1)
                }
            }

            if opts.syntheticTest {
                await runSyntheticStream(opts: opts)
            } else {
                guard opts.bundleId != nil || opts.appPath != nil || opts.windowId != nil else {
                    logStderr("stream requires one of --bundle-id, --app, --window-id, or --synthetic-test")
                    printUsage()
                    exit(1)
                }
                if #available(macOS 12.3, *) {
                    await runLiveStream(opts: opts)
                } else {
                    logStderr("ScreenCaptureKit requires macOS 12.3 or newer")
                    exit(1)
                }
            }

        case "-h", "--help", "help":
            printUsage()

        default:
            logStderr("Unknown subcommand: \(subcmd)")
            printUsage()
            exit(1)
        }
    }
}
