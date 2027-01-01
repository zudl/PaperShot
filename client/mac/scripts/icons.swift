import AppKit

let client = URL(fileURLWithPath: #filePath).appending(path: "../../..").standardized
let assets = client.appending(path: "assets")

func art(_ name: String) throws -> String {
    try String(contentsOf: assets.appending(path: "\(name).svg"), encoding: .utf8)
}
func image(_ svg: String) -> NSImage { NSImage(data: Data(svg.utf8))! }

func png(_ side: Int, _ image: NSImage) -> Data {
    let bitmap = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: side, pixelsHigh: side, bitsPerSample: 8, samplesPerPixel: 4,
        hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
    image.draw(in: NSRect(x: 0, y: 0, width: side, height: side))
    return bitmap.representation(using: .png, properties: [:])!
}

func dockIcon(to output: URL) throws {
    let app = image(try art("app"))
    let small = try [16, 32, 64].map { image(try art("app-\($0)")) }
    let set = FileManager.default.temporaryDirectory.appending(path: "\(UUID()).iconset")
    try FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: set) }
    for (index, side) in [16, 32, 128, 256, 512].enumerated() {
        let standard = index < 2 ? small[index] : app
        let retina = index < 2 ? small[index + 1] : app
        try png(side, standard).write(to: set.appending(path: "icon_\(side)x\(side).png"))
        try png(side * 2, retina).write(to: set.appending(path: "icon_\(side)x\(side)@2x.png"))
    }
    let iconutil = try Process.run(
        URL(fileURLWithPath: "/usr/bin/iconutil"),
        arguments: ["-c", "icns", set.path, "-o", output.path])
    iconutil.waitUntilExit()
    guard iconutil.terminationStatus == 0 else {
        throw CocoaError(.fileWriteUnknown, userInfo: [NSURLErrorKey: output])
    }
}
try dockIcon(to: client.appending(path: "mac/bundle/app.icns"))

// Windows: a compiled resource file, which the linker takes without a resource compiler.
var resources = Data()
func little<T: FixedWidthInteger>(_ value: T) -> Data { withUnsafeBytes(of: value.littleEndian) { Data($0) } }
func resource(type: UInt16, id: UInt16, _ data: Data) {
    resources += little(UInt32(data.count)) + little(UInt32(32))
    for ordinal in [type, id] { resources += little(UInt16.max) + little(ordinal) }
    resources += Data(count: 16) + data + Data(count: (4 - data.count % 4) % 4)
}
let (icon, group): (UInt16, UInt16) = (3, 14)
let sides = [16, 20, 24, 32, 40, 48, 64, 256]

func windowsApp() throws -> [Data] {
    let master = image(try art("windows"))
    return try sides.map { side in
        let drawing = side < 40 ? image(try art("windows-\(side)")) : master
        return png(side, drawing)
    }
}

let iconHeader = little(UInt16(0)) + little(UInt16(1)) + little(UInt16(sides.count))
func iconEntry(side: Int, bytes: Int) -> Data {
    // The width and height bytes encode 256 as zero.
    Data([UInt8(side % 256), UInt8(side % 256), 0, 0]) + little(UInt16(1)) + little(UInt16(32))
        + little(UInt32(bytes))
}

resource(type: 0, id: 0, Data())
// The number of a group is its name in client/win; the .exe shows the first.
let tray = try [art("tray"), art("tray-recording"), art("tray-update")]
let trays = ["#000", "#fff"].flatMap { ink in
    tray.map { svg in
        let drawing = image(svg.replacing("\"#000\"", with: "\"\(ink)\""))
        return sides.map { png($0, drawing) }
    }
}
for (index, rasters) in ([try windowsApp()] + trays).enumerated() {
    var directory = iconHeader
    for (offset, (side, raster)) in zip(sides, rasters).enumerated() {
        let id = UInt16(index * sides.count + offset + 1)
        resource(type: icon, id: id, raster)
        directory += iconEntry(side: side, bytes: raster.count) + little(id)
    }
    resource(type: group, id: UInt16(index + 1), directory)
}
try resources.write(to: client.appending(path: "win/icons.res"))
