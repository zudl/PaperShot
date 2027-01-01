// Exit: 0 passed, 1 a check failed, 3 stopped (input of the user, system window, foreign overlay), 4 the latency is undecided.
import AppKit
import AVFoundation
import Carbon.HIToolbox

struct Stop: Error {
    let why: String
    var code: Int32 = 3
}

setvbuf(stdout, nil, _IONBF, 0)
let arguments = CommandLine.arguments
guard arguments.count > 4 else { print("usage: l2 <app> <home> <data folder> <scenario...>"); exit(2) }
let (appPath, home) = (arguments[1], arguments[2])
let history = "\(home)/Library/Application Support/\(arguments[3])/history"
let server = ProcessInfo.processInfo.environment["L2_SERVER"]
let app = NSApplication.shared
// As the applications of a user: one without an icon loses the front when another gives its icon up.
app.setActivationPolicy(.regular)
app.finishLaunching()
let clipboard = NSPasteboard.general
let screens = NSScreen.screens
var pid: pid_t = 0
var launched = 0.0
var captured = 0.0
var failed = false
var undecided = false
let latencySamples = 10

func now() -> Double { Double(DispatchTime.now().uptimeNanoseconds) / 1e6 }
let began = now()
/// Our windows get their events only here.
func pause(_ seconds: Double) {
    let end = Date(timeIntervalSinceNow: seconds)
    repeat {
        if let event = app.nextEvent(matching: .any, until: end, inMode: .default, dequeue: true) { app.sendEvent(event) }
    } while end.timeIntervalSinceNow > 0
}
func check(_ name: String, _ passed: Bool, _ detail: String = "") {
    print(passed ? "PASS" : "FAIL", name, detail)
    failed = failed || !passed
}

struct Window {
    let id: Int, pid: pid_t, owner: String, layer: Int, bounds: CGRect
    init?(_ row: [String: Any]) {
        guard let id = row[kCGWindowNumber as String] as? Int,
              let pid = row[kCGWindowOwnerPID as String] as? pid_t,
              let box = row[kCGWindowBounds as String] as? NSDictionary,
              let bounds = CGRect(dictionaryRepresentation: box),
              // Some applications keep invisible windows over everything.
              row[kCGWindowAlpha as String] as? Double ?? 1 > 0.01 else { return nil }
        (self.id, self.pid, self.bounds) = (id, pid, bounds)
        owner = row[kCGWindowOwnerName as String] as? String ?? ""
        layer = row[kCGWindowLayer as String] as? Int ?? 0
    }
}
func windows() -> [Window] {
    let rows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]]
    return (rows ?? []).compactMap(Window.init)
}
func opened() -> Window? { windows().first { $0.pid == pid && $0.layer == 0 && $0.bounds.height > 200 } }
func tab() -> Window? { windows().first { $0.pid == pid && $0.layer == 0 && $0.bounds.width < 40 && $0.bounds.height > 100 } }
func areas() -> [Window] { windows().filter { $0.pid == pid && $0.layer == 25 && min($0.bounds.width, $0.bounds.height) > 150 } }
/// The system tells bounds in whole points, so of a window on an odd pixel one more.
func isWide(_ window: Window, _ width: Double) -> Bool { (0...1).contains(window.bounds.width - width) }
func area() -> Window? {
    guard windows().contains(where: { $0.pid == pid && $0.layer == 26 && isWide($0, 120) }) else { return nil }
    return areas().first
}
func control(_ width: Double) throws -> CGRect {
    try found("control \(width) pt wide") { windows().first { $0.pid == pid && $0.layer == 26 && isWide($0, width) }?.bounds }
}
func overlays() -> [Window] { windows().filter { $0.pid == pid && $0.layer == 1000 } }

func window(at point: CGPoint) -> Window? {
    let at = NSPoint(x: point.x, y: screens[0].frame.maxY - point.y)
    var id = 0
    while true {
        id = NSWindow.windowNumber(at: at, belowWindowWithWindowNumber: id)
        if id <= 0 { return nil }
        let rows = CGWindowListCopyWindowInfo(.optionIncludingWindow, CGWindowID(id)) as? [[String: Any]]
        if let found = rows?.first.flatMap(Window.init) { return found }
    }
}

let known = Set((ProcessInfo.processInfo.environment["L2_KNOWN_WINDOWS"] ?? "").split(separator: ",").map { Int($0) })
func refuseForeignWindows() throws {
    let asking = ["universalAccessAuthWarn", "UserNotificationCenter", "SecurityAgent", "CoreServicesUIAgent", "coreautha"]
    let system = ["Window Server", "Dock", "Control Center", "Notification Center", "Wallpaper", "WindowManager", "Spotlight"]
    for window in windows() where !known.contains(window.id) && window.pid != pid && window.pid != getpid() {
        if asking.contains(window.owner) { throw Stop(why: "system window \(window.id) of \(window.owner)") }
        let covers = window.layer >= 25 && window.bounds.width > 1200 && window.bounds.height > 700
        if covers && !system.contains(window.owner) { throw Stop(why: "overlay of \(window.owner)") }
    }
}

let source = CGEventSource(stateID: .hidSystemState)
let tag = Int64.random(in: 1...Int64.max)
let modifierKeys: [(Int, CGEventFlags)] = [
    (kVK_Control, .maskControl), (kVK_Option, .maskAlternate), (kVK_Shift, .maskShift), (kVK_Command, .maskCommand),
]
let chord: CGEventFlags = [.maskControl, .maskAlternate, .maskCommand]
var interrupted: String?
/// The user took over: the session is theirs.
var takenOver = false
var tap: CFMachPort?

/// Every event without our tag is the user's.
func watchForUser() throws {
    let kinds: [CGEventType] = [.keyDown, .flagsChanged, .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel,
                                .mouseMoved, .leftMouseDragged, .rightMouseDragged]
    let mask = kinds.reduce(CGEventMask(0)) { $0 | 1 << $1.rawValue }
    tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap, options: .listenOnly, eventsOfInterest: mask, callback: { _, kind, event, _ in
        if kind == .tapDisabledByTimeout || kind == .tapDisabledByUserInput {
            tap.map { CGEvent.tapEnable(tap: $0, enable: true) }
        } else if event.getIntegerValueField(.eventSourceUserData) != tag {
            interrupted = "input of the user (\(kind.rawValue))"
            takenOver = true
        }
        return Unmanaged.passUnretained(event)
    }, userInfo: nil)
    guard let tap, let port = CFMachPortCreateRunLoopSource(nil, tap, 0) else { throw Stop(why: "no input monitoring") }
    CFRunLoopAddSource(CFRunLoopGetMain(), port, .commonModes)
}
let signals = [SIGTERM, SIGINT, SIGHUP].map { number in
    signal(number, SIG_IGN)
    let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
    source.setEventHandler { interrupted = "signal" }
    source.resume()
    return source
}
func proceed() throws { if let interrupted { throw Stop(why: interrupted) } }

@discardableResult
func until(_ what: String, _ seconds: Double = 10, _ done: () -> Bool) throws -> Double {
    let start = now()
    while !done() {
        try proceed()
        if now() - start > seconds * 1000 { throw Stop(why: "no \(what) in \(seconds) s", code: 1) }
        pause(0.001)
    }
    return now() - start
}

/// The first answer of `find`: a list read again may be shorter.
func found<T>(_ what: String, _ seconds: Double = 10, _ find: () -> T?) throws -> T {
    var answer: T?
    try until(what, seconds) {
        answer = find()
        return answer != nil
    }
    return answer!
}

func post(_ event: CGEvent, _ flags: CGEventFlags) {
    event.flags = flags
    event.setIntegerValueField(.eventSourceUserData, value: tag)
    event.post(tap: .cghidEventTap)
}
func post(key code: Int, down: Bool, _ flags: CGEventFlags) {
    post(CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(code), keyDown: down)!, flags)
}
var heldKeys: [Int] = []
var heldButton: CGEventType?
func releaseHeld() {
    while let code = heldKeys.popLast() { post(key: code, down: false, []) }
    guard let up = heldButton else { return }
    let at = CGEvent(source: nil)!.location
    if !isOurs(window(at: at)) { cancelDrag() }
    mouse(up, at)
    heldButton = nil
}
/// Else the release would drop a file into the window under the pointer.
func cancelDrag() {
    post(key: kVK_Escape, down: true, [])
    post(key: kVK_Escape, down: false, [])
    pause(0.3)
}
/// Whether an application, by its menu PaperShot, holds the chord with this digit.
func isHeld(_ code: Int) -> Bool {
    var hotkey: EventHotKeyRef?
    let status = RegisterEventHotKey(UInt32(code), UInt32(cmdKey | optionKey | controlKey), EventHotKeyID(signature: 0, id: 1),
                                     GetApplicationEventTarget(), OptionBits(kEventHotKeyExclusive), &hotkey)
    if let hotkey { UnregisterEventHotKey(hotkey) }
    return status != noErr
}
enum Receiving { case overlay, area, papershot, driver, finder(Int) }
/// When the key went down. A chord of PaperShot goes to it whoever is in front.
@discardableResult
func press(_ code: Int, _ flags: CGEventFlags = [], to receiver: Receiving? = nil) throws -> Double {
    try refuseForeignWindows()
    let ready = switch receiver {
    case nil: isHeld(code)
    case .overlay: !overlays().isEmpty
    case .area: area() != nil
    case .papershot: isActive()
    case .driver: app.isActive && receiving.isKeyWindow
    case let .finder(id): finderIsActive() && finderWindows().first?.id == id
    }
    guard ready else { throw Stop(why: "the key \(code) would go elsewhere") }
    pause(0)
    try proceed()
    // Real keys: flags alone stay on in the whole session.
    var on: CGEventFlags = []
    for (modifier, flag) in modifierKeys where flags.contains(flag) {
        on.insert(flag)
        heldKeys.append(modifier)
        post(key: modifier, down: true, on)
    }
    let start = now()
    post(key: code, down: true, flags)
    post(key: code, down: false, flags)
    releaseHeld()
    return start
}
func mouse(_ kind: CGEventType, _ at: CGPoint, _ flags: CGEventFlags = []) {
    let right = kind == .rightMouseDown || kind == .rightMouseUp
    let event = CGEvent(mouseEventSource: source, mouseType: kind, mouseCursorPosition: at, mouseButton: right ? .right : .left)!
    if kind != .mouseMoved { event.setIntegerValueField(.mouseEventClickState, value: 1) }
    post(event, flags)
}
func isOurs(_ window: Window?) -> Bool { window?.pid == pid || window?.pid == getpid() }
func mouseDown(_ at: CGPoint, right: Bool = false) throws {
    try proceed()
    mouse(.mouseMoved, at)
    pause(0.05)
    try refuseForeignWindows()
    try proceed()
    guard isOurs(window(at: at)) else { throw Stop(why: "the window under the pointer is not ours") }
    heldButton = right ? .rightMouseUp : .leftMouseUp
    mouse(right ? .rightMouseDown : .leftMouseDown, at)
    pause(0.03)
}
func mouseUp(_ at: CGPoint) {
    if let up = heldButton { mouse(up, at) }
    heldButton = nil
}
func click(_ at: CGPoint) throws {
    try mouseDown(at)
    mouseUp(at)
}
/// At the speed of a hand; `release` false leaves the button down. `target`: the only window that may get a drop.
func drag(_ from: CGPoint, _ to: CGPoint, release: Bool = true, into target: NSWindow? = nil) throws {
    try mouseDown(from)
    for step in 1...15 {
        try proceed()
        let part = Double(step) / 15
        mouse(.leftMouseDragged, CGPoint(x: from.x + (to.x - from.x) * part, y: from.y + (to.y - from.y) * part))
        pause(0.016)
    }
    guard release else { return }
    let under = window(at: to)
    guard target.map({ $0.windowNumber == under?.id }) ?? isOurs(under) else {
        throw Stop(why: "the window under the pointer changed during the drag: \(under.map { "\($0.owner), layer \($0.layer)" } ?? "none")")
    }
    try proceed()
    mouseUp(to)
}

/// Every device pixel holds its own position: r = x, g = y, b = the high bits of both.
func pattern(_ x: Int, _ y: Int) -> [Int] { [x & 255, y & 255, ((x >> 8) * 16 + (y >> 8)) & 255] }
final class Pattern: NSView {
    var clicks = 0
    override func mouseDown(with _: NSEvent) { clicks += 1 }
    override func acceptsFirstMouse(for _: NSEvent?) -> Bool { true }
    override var isFlipped: Bool { true }
    override func draw(_: NSRect) {
        let scale = window!.backingScaleFactor
        let (width, height) = (Int(bounds.width * scale), Int(bounds.height * scale))
        var pixels = [UInt8](repeating: 255, count: width * height * 4)
        for y in 0..<height {
            for x in 0..<width {
                for (channel, value) in pattern(x, y).enumerated() { pixels[(y * width + x) * 4 + channel] = UInt8(value) }
            }
        }
        let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!,
                            bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                            provider: CGDataProvider(data: Data(pixels) as CFData)!, decode: nil, shouldInterpolate: false, intent: .defaultIntent)!
        let context = NSGraphicsContext.current!.cgContext
        context.interpolationQuality = .none
        context.translateBy(x: 0, y: bounds.height)
        context.scaleBy(x: 1, y: -1)
        context.draw(image, in: bounds)
    }
}
final class Receiver: NSTextView {
    var dropped: [URL] = []
    override func draggingEntered(_: NSDraggingInfo) -> NSDragOperation { .copy }
    override func draggingUpdated(_: NSDraggingInfo) -> NSDragOperation { .copy }
    override func prepareForDragOperation(_: NSDraggingInfo) -> Bool { true }
    override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
        dropped = info.draggingPasteboard.readObjects(forClasses: [NSURL.self]) as? [URL] ?? []
        return !dropped.isEmpty
    }
    override func keyDown(with event: NSEvent) {
        if event.modifierFlags.contains(.command) && event.keyCode == kVK_ANSI_V { paste(nil) }
    }
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        keyDown(with: event)
        return true
    }
    var attachments: [NSTextAttachment] {
        var found: [NSTextAttachment] = []
        textStorage!.enumerateAttribute(.attachment, in: NSRange(location: 0, length: textStorage!.length)) { value, _, _ in
            if let value = value as? NSTextAttachment { found.append(value) }
        }
        return found
    }
}
final class KeyWindow: NSWindow { override var canBecomeKey: Bool { true } }
func show(_ view: NSView, on screen: NSScreen, top: Double) -> NSWindow {
    show(view, at: NSRect(x: screen.frame.minX + 100, y: screen.frame.maxY - top - 300, width: 500, height: 300))
}
func show(_ view: NSView, at frame: NSRect) -> NSWindow {
    let window = KeyWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
    window.colorSpace = .sRGB
    window.isReleasedWhenClosed = false
    window.contentView = view
    window.orderFrontRegardless()
    return window
}
var patterns: [NSWindow] = []
let receiver = Receiver(frame: NSRect(x: 0, y: 0, width: 500, height: 300))
var receiving: NSWindow!
func showTestWindows() {
    patterns = screens.map { show(Pattern(), on: $0, top: 150) }
    receiver.importsGraphics = true
    receiver.registerForDraggedTypes([.fileURL])
    receiving = show(receiver, on: screens[0], top: 470)
}

func point(_ window: NSWindow, _ x: Double, _ y: Double) -> CGPoint {
    CGPoint(x: window.frame.minX + x, y: screens[0].frame.maxY - window.frame.maxY + y)
}
func comeToFront() throws {
    // The window of a capture opens after the clipboard is filled, and takes the keyboard.
    pause(max(0, captured + 500 - now()) / 1000)
    app.activate(ignoringOtherApps: true)
    // Else the captures show the windows of the user.
    patterns.forEach { $0.orderFrontRegardless() }
    receiving.makeKeyAndOrderFront(nil)
    receiving.makeFirstResponder(receiver)
    try until("focus") {
        app.activate(ignoringOtherApps: true)
        return NSWorkspace.shared.frontmostApplication?.processIdentifier == getpid() && receiving.isKeyWindow
    }
}

var papershot: NSRunningApplication?
func launch() throws {
    guard !NSWorkspace.shared.runningApplications.contains(where: { $0.bundleURL?.path == appPath }) else { throw Stop(why: "PaperShot runs already") }
    let configuration = NSWorkspace.OpenConfiguration()
    configuration.createsNewApplicationInstance = true
    // Nothing answers there: a run uploads nowhere, or to a server of its own.
    configuration.environment = ["HOME": home, "PAPERSHOT_BASE_URL": server ?? "http://127.0.0.1:9/screen-run"]
    var failure: Error?
    NSWorkspace.shared.openApplication(at: URL(fileURLWithPath: appPath), configuration: configuration) { running, error in
        DispatchQueue.main.async { (papershot, failure) = (running, error) }
    }
    // Not interruptible: whatever starts is ours to end.
    let end = now() + 30000
    while papershot == nil && failure == nil && now() < end { pause(0.01) }
    guard let papershot else { throw Stop(why: "PaperShot did not start: \(failure.map { "\($0)" } ?? "no answer")") }
    pid = papershot.processIdentifier
    launched = now()
    let taken = try found("menu of PaperShot") { menuItems() }.map(\.title).filter { $0.contains("shortcut taken") }
    guard taken.isEmpty else { throw Stop(why: "taken by another application: \(taken)") }
    try comeToFront()
}
func menuItems() -> [(title: String, item: AXUIElement)]? {
    func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }
    func children(_ element: AXUIElement) -> [AXUIElement] { attribute(element, kAXChildrenAttribute) as? [AXUIElement] ?? [] }
    guard let bar = attribute(AXUIElementCreateApplication(pid), "AXExtrasMenuBar") else { return nil }
    let entries = children(bar as! AXUIElement).flatMap(children).flatMap(children)
    return entries.isEmpty ? nil : entries.compactMap { entry in
        (attribute(entry, kAXTitleAttribute) as? String).map { ($0, entry) }
    }
}
@discardableResult
func openOverlays() throws -> Double {
    let start = try press(kVK_ANSI_5, chord)
    try until("overlay") { overlays().count == screens.count }
    let time = now() - start
    captured = now()
    return time
}
func closed() -> Bool { (try? until("closed overlay") { overlays().isEmpty }) != nil }

/// The change of the clipboard that is ours or of PaperShot.
var ownedClipboard = clipboard.changeCount
func copied(_ act: () throws -> Void) throws -> (image: NSBitmapImageRep, time: Double) {
    let before = clipboard.changeCount
    try act()
    let time = try until("image on the clipboard") {
        clipboard.changeCount != before && clipboard.types?.contains(.png) == true
    }
    guard let image = clipboard.data(forType: .png).flatMap(NSBitmapImageRep.init(data:)) else { throw Stop(why: "unreadable image") }
    ownedClipboard = clipboard.changeCount
    return (image, time)
}
/// The part of the pixels of `area` that shows the pattern from (`x`, `y`) on.
func match(_ image: NSBitmapImageRep, _ x: Int, _ y: Int, in area: CGRect? = nil) -> Double {
    let area = area ?? CGRect(x: 0, y: 0, width: image.pixelsWide, height: image.pixelsHigh)
    var (good, all) = (0, 0)
    for row in stride(from: Int(area.minY), to: Int(area.maxY), by: 7) {
        for column in stride(from: Int(area.minX), to: Int(area.maxX), by: 7) {
            var pixel = [Int](repeating: 0, count: 4)
            image.getPixel(&pixel, atX: column, y: row)
            good += zip(pixel, pattern(column + x, row + y)).allSatisfy { abs($0 - $1) <= 3 } ? 1 : 0
            all += 1
        }
    }
    return all == 0 ? 0 : Double(good) / Double(all)
}

func capture(core: Bool) throws {
    for (index, window) in patterns.enumerated() {
        let scale = Int(window.backingScaleFactor)
        try openOverlays()
        let area = try copied { try drag(point(window, 20, 20), point(window, 120, 100)) }.image
        check("drag on display \(index)", area.pixelsWide == 100 * scale + 1 && area.pixelsHigh == 80 * scale + 1
            && match(area, 20 * scale, 20 * scale) > 0.99 && closed(), "\(area.pixelsWide)x\(area.pixelsHigh) at \(scale)x")
        if core {
            let image = try pasted()
            check("paste", image?.pixelsWide == area.pixelsWide && image?.pixelsHigh == area.pixelsHigh
                && image.map { match($0, 20 * scale, 20 * scale) } ?? 0 > 0.99)
            return
        }
    }
    let scale = Int(patterns[0].backingScaleFactor)
    try openOverlays()
    let first = try copied { try drag(point(patterns[0], 20, 20), point(patterns[0], 120, 100)) }.image
    _ = closed()
    try openOverlays()
    let again = try copied { try press(kVK_ANSI_R, to: .overlay) }.image
    check("previous area", again.size == first.size && match(again, 20 * scale, 20 * scale) > 0.99 && closed())

    // Opened after the app started.
    let room = screens[0].visibleFrame
    let middle = NSRect(x: room.midX - 250, y: room.midY - 150, width: 500, height: 300)
    let late = show(Pattern(), at: middle)
    // The window of the capture before has the front, and can cover the point.
    late.orderFrontRegardless()
    try until("late window") { window(at: point(late, 400, 50))?.id == late.windowNumber }
    try openOverlays()
    _ = try copied { try press(kVK_ANSI_R, to: .overlay) }
    let above = try? until("capture above the late window", 2) { overlays().isEmpty && window(at: point(late, 250, 150))?.pid == pid }
    check("a capture opens over the late window", above != nil)
    // Becoming active, PaperShot raises its window: not after the late one.
    try until("active PaperShot", 3) { isActive() }
    pause(0.3)
    // Else a click takes the window of the capture over it.
    late.orderFrontRegardless()
    try until("late window in front") { window(at: point(late, 250, 150))?.id == late.windowNumber }
    try openOverlays()
    let under = try copied { try click(point(late, 400, 50)) }.image
    check("later windows are in the picture", under.pixelsWide == 500 * scale && match(under, 0, 0) == 1 && closed(), "\(match(under, 0, 0))")
    late.close()

    try comeToFront()
    try press(kVK_ANSI_V, .maskCommand, to: .driver)
    try until("paste") { !receiver.attachments.isEmpty }
    let pasted = receiver.attachments.first?.fileWrapper?.regularFileContents.flatMap(NSBitmapImageRep.init(data:))
    check("paste", receiver.attachments.count == 1 && pasted?.pixelsWide == under.pixelsWide && pasted?.size == under.size
        && pasted.map { match($0, 0, 0) } ?? 0 > 0.99, "\(pasted?.size ?? .zero) points")
    receiver.string = ""

    let before = clipboard.changeCount
    let (from, to) = (point(patterns[0], 20, 20), point(patterns[0], 90, 90))
    try openOverlays()
    try press(kVK_Escape, to: .overlay)
    check("Esc at once", closed())
    try openOverlays()
    try drag(from, to, release: false)
    try press(kVK_Escape, to: .overlay)
    check("Esc during the drag", closed())
    mouseUp(to)
    try openOverlays()
    try mouseDown(to, right: true)
    mouseUp(to)
    check("right click", closed())
    pause(0.3)
    check("the ways out copy nothing", clipboard.changeCount == before)
}

func isolatedWindow(core: Bool) throws {
    let leftmost = screens.map { $0.frame.minX }.min()
    for (index, screen) in screens.enumerated() {
        let visible = screen.visibleFrame
        let offscreen = screen.frame.minX == leftmost
        let x = offscreen ? screen.frame.minX - 44 : visible.midX - 240
        let bounds = NSRect(x: x, y: visible.midY - 160, width: 480, height: 300)
        try isolatedWindow(in: bounds, click: nil, latency: !core && index == 0, offscreen: offscreen)
        if core { return }
    }
    for upper in screens {
        guard let lower = screens.first(where: {
            $0.frame.maxY == upper.frame.minY && $0.backingScaleFactor != upper.backingScaleFactor
                && min($0.frame.maxX, upper.frame.maxX) - max($0.frame.minX, upper.frame.minX) >= 760
        }) else { continue }
        let x = max(lower.frame.minX, upper.frame.minX) + 60
        // The menu bar of the lower display is over the window.
        let frame = NSRect(x: x, y: upper.frame.minY - 150, width: 480, height: 300)
        let at = CGPoint(x: x + 64, y: screens[0].frame.maxY - frame.minY - 20)
        try isolatedWindow(in: frame, click: at, latency: false, offscreen: false)
        return
    }
    print("SKIP window cross-display scale: no vertically adjoining displays of different scales")
}

func isolatedWindow(in box: NSRect, click wanted: CGPoint?, latency: Bool, offscreen: Bool) throws {
    final class Tile: NSView {
        let colour: NSColor
        let mark: NSRect?

        init(_ colour: NSColor, mark: NSRect? = nil) {
            self.colour = colour
            self.mark = mark
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { nil }

        override func draw(_: NSRect) {
            colour.setFill()
            NSBezierPath.fill(bounds)
            if let mark {
                NSColor(srgbRed: 0, green: 0, blue: 1, alpha: 1).setFill()
                NSBezierPath.fill(mark)
            }
        }
    }

    let mark = NSRect(x: 32, y: 30, width: 80, height: 60)
    let owner = NSWindow(contentRect: box, styleMask: [.titled], backing: .buffered, defer: false)
    owner.isReleasedWhenClosed = false
    owner.title = "Window capture fixture"
    owner.hasShadow = true
    owner.colorSpace = .sRGB
    owner.contentView = Tile(.white, mark: mark)
    owner.setFrameOrigin(box.origin)
    owner.makeKeyAndOrderFront(nil)

    let child = show(Tile(NSColor(srgbRed: 0, green: 1, blue: 0, alpha: 1)),
                     at: NSRect(x: owner.frame.maxX, y: box.minY + 45, width: 26, height: 104))
    owner.addChildWindow(child, ordered: .above)
    let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 240, height: 108),
                         styleMask: [.titled], backing: .buffered, defer: false)
    sheet.isReleasedWhenClosed = false
    sheet.colorSpace = .sRGB
    sheet.contentView = Tile(NSColor(srgbRed: 1, green: 0.5, blue: 0, alpha: 1))
    owner.beginSheet(sheet)
    let anchor = NSView(frame: NSRect(x: box.width - 4, y: 184, width: 4, height: 20))
    owner.contentView!.addSubview(anchor)
    let popover = NSPopover()
    let popoverContent = NSViewController()
    popoverContent.view = Tile(NSColor(srgbRed: 0, green: 1, blue: 1, alpha: 1))
    popoverContent.view.setFrameSize(NSSize(width: 125, height: 72))
    popover.contentViewController = popoverContent
    popover.animates = false
    popover.show(relativeTo: anchor.bounds, of: anchor, preferredEdge: .maxX)

    let cover = show(Tile(NSColor(srgbRed: 1, green: 0, blue: 1, alpha: 1)),
                     at: owner.convertToScreen(mark.insetBy(dx: -6, dy: -6)))
    defer {
        popover.close()
        owner.endSheet(sheet)
        owner.removeChildWindow(child)
        cover.close()
        child.close()
        owner.close()
    }
    // The system has put it back on the display.
    if owner.frame.origin.x != box.minX { owner.setFrameOrigin(NSPoint(x: box.minX, y: owner.frame.minY)) }
    cover.setFrameOrigin(owner.convertToScreen(mark.insetBy(dx: -6, dy: -6)).origin)
    let at = wanted ?? point(owner, 64, 110)
    let covered = point(cover, cover.frame.width / 2, cover.frame.height / 2)
    try until("window fixtures") {
        let listed = windows()
        return listed.contains { $0.id == sheet.windowNumber && $0.bounds.height >= 108 }
            && listed.contains { $0.id == popoverContent.view.window?.windowNumber }
            && window(at: at)?.id == owner.windowNumber && window(at: covered)?.id == cover.windowNumber
    }

    func inspect(_ image: NSBitmapImageRep) {
        let (width, height) = (image.pixelsWide, image.pixelsHigh)
        let corners = [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)]
        let transparent = corners.map { image.colorAt(x: $0.0, y: $0.1)?.alphaComponent ?? 1 }
        let scale = owner.backingScaleFactor
        check("window PNG transparent corners", image.hasAlpha && transparent.allSatisfy { $0 == 0 },
              "\(width)x\(height) at \(scale)x, corner alpha \(transparent)")
        var (hidden, tab, modal, popup, occluder) = (0, 0, 0, 0, 0)
        var (left, top, right, bottom) = (width, height, -1, -1)
        var (opaqueTop, opaqueBottom, shadowTop, shadowBottom) = (height, -1, height, -1)
        var pixel = [Int](repeating: 0, count: 4)
        for y in 0..<height {
            for x in 0..<width {
                image.getPixel(&pixel, atX: x, y: y)
                let (r, g, b, a) = (pixel[0], pixel[1], pixel[2], image.hasAlpha ? pixel[3] : 255)
                if a >= 250 {
                    opaqueTop = min(opaqueTop, y)
                    opaqueBottom = max(opaqueBottom, y)
                    // The sheet dims the rest.
                    if r < 30 && g < 30 && b > 100 {
                        hidden += 1
                        left = min(left, x)
                        top = min(top, y)
                        right = max(right, x)
                        bottom = max(bottom, y)
                    }
                    if r < 30 && g > 100 && b < 30 { tab += 1 }
                    if r > 200 && (80...180).contains(g) && b < 30 { modal += 1 }
                    if r < 30 && g > 100 && b > 100 { popup += 1 }
                    if r > 100 && g < 30 && b > 100 { occluder += 1 }
                } else if a > 0 {
                    shadowTop = min(shadowTop, y)
                    shadowBottom = max(shadowBottom, y)
                }
            }
        }
        check("window system shadow", opaqueBottom >= opaqueTop
            && (shadowTop < opaqueTop - 3 || shadowBottom > opaqueBottom + 3),
              "opaque y \(opaqueTop)...\(opaqueBottom), shadow y \(shadowTop)...\(shadowBottom)")
        check("window has covered pixels and omits the covering window", hidden > 25 && occluder == 0,
              "covered colour samples \(hidden), covering colour samples \(occluder)")
        let (markWidth, markHeight) = (right - left + 1, bottom - top + 1)
        let dpiScale = CGFloat(width) / image.size.width
        check("window native scale and space for shadow", markWidth == Int(mark.width * scale)
            && markHeight == Int(mark.height * scale) && abs(dpiScale - scale) < 0.02
            && width > Int(owner.frame.width * scale) && height > Int(owner.frame.height * scale),
              "mark \(markWidth)x\(markHeight), frame \(owner.frame.size), PNG \(width)x\(height), scale \(dpiScale)/\(scale)")
        if offscreen {
            check("window retains content outside the display",
                  owner.frame.minX + mark.minX < screens.map { $0.frame.minX }.min()!
                  && markWidth == Int(mark.width * scale), "\(owner.frame), displays \(screens.map(\.frame))")
        }
        check("window includes its child", tab > 25, "child colour samples \(tab)")
        check("window includes its sheet", modal > 25, "sheet colour samples \(modal)")
        check("window includes its popover", popup > 25, "popover colour samples \(popup)")
    }

    let prior = items()
    var times: [Double] = []
    for sample in 0..<(latency ? latencySamples : 1) {
        try openOverlays()
        let output = try copied { try click(at) }
        times.append(output.time)
        try until("closed overlay") { overlays().isEmpty }
        if sample == 0 {
            inspect(output.image)
            let png = clipboard.data(forType: .png)
            let directory = URL(fileURLWithPath: history, isDirectory: true)
            let saved = try found("window history PNG") {
                items().subtracting(prior).lazy.compactMap { folder in
                    (try? FileManager.default.contentsOfDirectory(at: directory.appendingPathComponent(folder),
                                                                  includingPropertiesForKeys: nil))?
                        .first { $0.pathExtension == "png" }
                }.first.flatMap { try? Data(contentsOf: $0) }
            }
            check("window history PNG equals clipboard PNG", saved == png)
            // The text view takes the PNG whatever type it is asked for.
            let bitmap = clipboard.data(forType: .tiff).flatMap(NSBitmapImageRep.init(data:))
            let corner = bitmap?.colorAt(x: 0, y: 0)?.usingColorSpace(.sRGB)
            check("window TIFF is on white", corner.map {
                $0.alphaComponent == 1 && min($0.redComponent, $0.greenComponent, $0.blueComponent) > 0.99
            } == true, "\(String(describing: corner))")
        }
    }
    if latency {
        times.sort()
        let detail = String(format: "median %.0f, max %.0f ms (n=%d)",
                            (times[4] + times[5]) / 2, times.last!, times.count)
        check("window release to clipboard max of 10 ≤ 150 ms", times.last! <= 150, detail)
    }
}

func dragOut(core: Bool) throws {
    func take() throws -> Window {
        let old = opened()?.id
        try openOverlays()
        _ = try copied { try drag(point(patterns[0], 20, 20), point(patterns[0], 220, 140)) }
        return try found("window and tab") { opened().flatMap { $0.id == old || tab() == nil ? nil : $0 } }
    }
    var captureWindow = try take()
    check("the window takes the keyboard", (try? until("active PaperShot", 3) { isActive() }) != nil)
    if !core {
        let earlier = try take()
        try until("active PaperShot", 3) { isActive() }
        captureWindow = try take()
        check("the next capture takes the place of an untouched window", !windows().contains { $0.id == earlier.id })
        try until("active PaperShot", 3) { isActive() }
        try press(kVK_Return, to: .papershot)
        check("Enter gives the keyboard back over several captures", (try? until("driver", 3) { app.isActive && receiving.isKeyWindow }) != nil)
        try press(kVK_ANSI_V, .maskCommand, to: .driver)
        check("a paste right after Enter reaches it", (try? until("paste", 3) { !receiver.attachments.isEmpty }) != nil)
        receiver.string = ""
        captureWindow = try take()
        (patterns + [receiving]).forEach { $0.orderFrontRegardless() }
        let aside = try found("tab") { tab() }.bounds
        try drag(CGPoint(x: aside.midX, y: aside.midY), point(patterns[0], 250, 150), into: patterns[0])
        let back = (try? until("window", 3) { opened()?.id == captureWindow.id && tab() != nil }) != nil
        check("the window comes back from a drag without a drop", back)
    }
    let (x, y) = (captureWindow.bounds.midX, captureWindow.bounds.midY)
    try drag(CGPoint(x: x - 60, y: y - 30), CGPoint(x: x + 60, y: y + 30))

    let from = try found("tab") { tab() }.bounds
    try drag(CGPoint(x: from.midX, y: from.midY), point(receiving, 250, 150), into: receiving)
    try until("drop") { !receiver.dropped.isEmpty }
    let image = receiver.dropped.first.flatMap { try? Data(contentsOf: $0) }.flatMap(NSBitmapImageRep.init(data:))
    let scale = Int(patterns[0].backingScaleFactor)
    let same = image.map { match($0, 20 * scale, 20 * scale) } ?? 0
    check("the tab gives the file with what the first press drew", receiver.dropped.count == 1
        && image?.pixelsWide == 200 * scale + 1 && same > 0.8 && same < 0.999,
        "\(receiver.dropped.count) files, \(image?.pixelsWide ?? 0)x\(image?.pixelsHigh ?? 0), unchanged \(same)")
    check("the window closes after the drop", (try? until("closed window") { opened() == nil && tab() == nil }) != nil)
}

func isActive() -> Bool { NSRunningApplication(processIdentifier: pid)?.isActive == true }
func waitForEditor() throws -> CGRect {
    try found("Editor") { isActive() ? opened() : nil }.bounds
}
/// A capture of 380 x 240 points at (10, 10) of the pattern: above the window of the one before.
func captureForEditor() throws -> NSBitmapImageRep {
    let old = opened()?.id
    try openOverlays()
    let plain = try copied { try drag(point(patterns[0], 10, 10), point(patterns[0], 390, 250)) }.image
    try until("new window") { overlays().isEmpty && opened().map { $0.id != old } == true }
    return plain
}
/// Of the newest capture in the history of the run.
func lastMarks() -> [String] {
    guard let id = items().max(by: { ($0.count, $0) < ($1.count, $1) }),
          let data = FileManager.default.contents(atPath: "\(history)/\(id)/meta.json"),
          let meta = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
          let document = meta["document"] as? [String: Any] else { return ["unreadable"] }
    let marks = document["annotations"] as? [[String: Any]] ?? []
    return marks.compactMap { ($0["shape"] as? [String: Any])?["kind"] as? String }
}
func redactMiddle(_ editor: CGRect) throws {
    try press(kVK_ANSI_B, to: .papershot)
    try drag(CGPoint(x: editor.midX - 80, y: editor.midY - 50), CGPoint(x: editor.midX + 80, y: editor.midY + 50))
}
func checkRedacted(_ name: String, _ image: NSBitmapImageRep?, like plain: NSBitmapImageRep) {
    guard let image else { return check(name, false, "no image") }
    let (width, height) = (Double(image.pixelsWide), Double(image.pixelsHigh))
    let offset = 10 * Int(patterns[0].backingScaleFactor)
    let middle = match(image, offset, offset, in: CGRect(x: width / 2 - 40, y: height / 2 - 20, width: 80, height: 40))
    let corner = match(image, offset, offset, in: CGRect(x: 0, y: 0, width: width / 8, height: height / 8))
    check(name, image.pixelsWide == plain.pixelsWide && image.pixelsHigh == plain.pixelsHigh
        && middle < 0.1 && corner > 0.99, "unchanged: middle \(middle), corner \(corner)")
}
func pasted() throws -> NSBitmapImageRep? {
    try comeToFront()
    receiver.string = ""
    try press(kVK_ANSI_V, .maskCommand, to: .driver)
    try until("paste") { !receiver.attachments.isEmpty }
    defer { receiver.string = "" }
    return receiver.attachments.first?.fileWrapper?.regularFileContents.flatMap(NSBitmapImageRep.init(data:))
}

func closeWindow() throws {
    try press(kVK_ANSI_W, .maskCommand, to: .papershot)
    try until("closed window") { !windows().contains { $0.pid == pid && $0.layer == 0 } }
}

func pressDockIcon() throws {
    func children(_ element: AXUIElement) -> [AXUIElement] {
        var value: CFTypeRef?
        AXUIElementCopyAttributeValue(element, kAXChildrenAttribute as CFString, &value)
        return value as? [AXUIElement] ?? []
    }
    let icon = try found("icon in the Dock", 3) { () -> AXUIElement? in
        let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first
        let lists = dock.map { children(AXUIElementCreateApplication($0.processIdentifier)) } ?? []
        return lists.flatMap(children).first {
            var url: CFTypeRef?
            AXUIElementCopyAttributeValue($0, kAXURLAttribute as CFString, &url)
            return (url as? URL)?.standardizedFileURL.path == appPath
        }
    }
    AXUIElementPerformAction(icon, kAXPressAction as CFString)
}

func switching() throws {
    let policy = { NSRunningApplication(processIdentifier: pid)?.activationPolicy }
    if let left = opened() {
        try click(CGPoint(x: left.bounds.midX, y: left.bounds.minY + 17))
        try until("active PaperShot", 3) { isActive() }
        try closeWindow()
        try comeToFront()
    }
    check("no icon without a window", (try? until("accessory", 3) { policy() == .accessory }) != nil)
    _ = try captureForEditor()
    try until("active PaperShot", 3) { isActive() }
    check("an open window has an icon", policy() == .regular)
    let back = { (try? until("window with the keyboard", 3) { isActive() && opened() != nil }) != nil }
    func takesKeys() -> Bool { (try? copied { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }) != nil }

    try comeToFront()
    try press(kVK_Tab, .maskCommand, to: .driver)
    check("⌘Tab goes to the window", back() && takesKeys())
    for (name, act) in [("⌘Tab", { try press(kVK_Tab, .maskCommand, to: .driver) }), ("the Dock", pressDockIcon)] as [(String, () throws -> Void)] {
        try press(kVK_ANSI_M, .maskCommand, to: .papershot)
        try until("minimised window") { opened() == nil }
        pause(0.6)
        try comeToFront()
        try act()
        _ = back()
        // The window comes out of the Dock slowly, and has the keyboard at the end.
        pause(0.6)
        check("\(name) brings a minimised window back", back() && takesKeys())
    }

    let capture = opened()?.id
    try press(kVK_ANSI_8, chord)
    try until("Library") { opened().map { $0.id != capture } == true }
    try press(kVK_ANSI_Grave, .maskCommand, to: .papershot)
    check("⌘` goes to the other window", (try? until("other window", 3) { opened()?.id == capture }) != nil)
    try press(kVK_ANSI_W, .maskCommand, to: .papershot)
    try until("Library again") { opened().map { $0.id != capture } == true }
    try until("active PaperShot", 3) { isActive() }
    try closeWindow()
    check("the last window takes the icon with it", (try? until("accessory", 3) { policy() == .accessory }) != nil && alive())
}

func editor() throws {
    let plain = try captureForEditor()
    try redactMiddle(try waitForEditor())
    checkRedacted("Editor redacts and copies", try copied { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }.image, like: plain)
    try closeWindow()

    try comeToFront()
    let next = try captureForEditor()
    let window = try waitForEditor()
    try redactMiddle(window)
    let before = clipboard.changeCount
    try click(CGPoint(x: window.minX + 20, y: window.minY + 20))
    try until("closed Editor") { opened() == nil }
    let same = clipboard.changeCount == before
    let offset = 10 * Int(patterns[0].backingScaleFactor)
    let image = try pasted()
    check("closing the Editor leaves the capture on the clipboard", same && image?.pixelsWide == next.pixelsWide
        && image.map { match($0, offset, offset) } ?? 0 > 0.99)
}

func crop() throws {
    let plain = try captureForEditor()
    try press(kVK_ANSI_3, chord)
    let window = try waitForEditor()
    let from = CGPoint(x: window.midX - 100, y: window.midY - 60), to = CGPoint(x: window.midX + 100, y: window.midY + 60)
    func copy() throws -> NSBitmapImageRep { try copied { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }.image }
    func has(_ image: NSBitmapImageRep, _ width: Int, _ height: Int) -> Bool {
        abs(image.pixelsWide - width) <= 2 && abs(image.pixelsHigh - height) <= 2
    }
    let offset = 10 * Int(patterns[0].backingScaleFactor)
    try drag(from, to)
    let drawn = match(try copy(), offset, offset)
    check("a drag draws", drawn < 0.999, "unchanged \(drawn)")
    try press(kVK_Delete, to: .papershot)
    let left = match(try copy(), offset, offset)
    check("what was drawn is selected: Delete removes it", left > 0.999, "unchanged \(left)")

    let scale = Int(patterns[0].backingScaleFactor)
    try press(kVK_ANSI_C, to: .papershot)
    try drag(from, to)
    let cut = try copy()
    check("a drag crops", has(cut, 200 * scale, 120 * scale), "\(cut.pixelsWide)x\(cut.pixelsHigh)")
    try press(kVK_ANSI_Z, .maskCommand, to: .papershot)
    let whole = try copy()
    check("undo gives the whole capture back", has(whole, plain.pixelsWide, plain.pixelsHigh), "\(whole.pixelsWide)x\(whole.pixelsHigh)")
    try closeWindow()
}

/// Around the picture there is only the backing, as the system shows it.
func zoom() throws {
    _ = try captureForEditor()
    let first = try found("window") { opened() }
    func double(_ at: CGPoint) throws {
        for count in 1...2 {
            for kind in [CGEventType.leftMouseDown, .leftMouseUp] {
                try proceed()
                let event = CGEvent(mouseEventSource: source, mouseType: kind, mouseCursorPosition: at, mouseButton: .left)!
                event.setIntegerValueField(.mouseEventClickState, value: Int64(count))
                post(event, [])
                pause(0.03)
            }
        }
    }
    func colours(_ name: String) throws -> Int {
        let file = home + "/\(name).png"
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        task.arguments = ["-x", "-o", "-l\(first.id)", file]
        try task.run()
        task.waitUntilExit()
        guard let image = NSImage(contentsOfFile: file)?.representations.first as? NSBitmapImageRep else { throw Stop(why: "no picture of the window") }
        var seen = Set<[Int]>()
        for y in stride(from: image.pixelsHigh / 6, to: image.pixelsHigh * 5 / 6, by: 7) {
            for x in stride(from: 8, to: image.pixelsWide / 12, by: 9) {
                var pixel = [Int](repeating: 0, count: 4)
                image.getPixel(&pixel, atX: x, y: y)
                seen.insert(pixel)
            }
        }
        return seen.count
    }
    let size = { opened()?.bounds.size ?? .zero }
    let old = size()
    try double(CGPoint(x: first.bounds.midX, y: first.bounds.minY + 17))
    try until("zoomed window") { size().width > old.width + 100 }
    pause(0.6)
    let zoomed = try colours("zoomed")
    check("only the backing is around the picture after a zoom", zoomed == 1, "\(zoomed) colours, \(size())")
    let now = try found("window") { opened() }.bounds
    try double(CGPoint(x: now.midX, y: now.minY + 17))
    try until("window of before") { size() == old }
    try closeWindow()
}

func items() -> Set<String> {
    Set((try? FileManager.default.contentsOfDirectory(atPath: history)) ?? [])
}
/// Above a selection, which is at 1000.
func stopButton() -> Window? { windows().first { $0.pid == pid && $0.layer == 1001 && isWide($0, 88) } }
func untilRecording() throws {
    try until("recording") { stopButton() != nil }
}
func chooseDiscard() throws {
    let item = try found("Discard Recording") { menuItems()?.first { $0.title == "Discard Recording" }?.item }
    AXUIElementPerformAction(item, kAXPressAction as CFString)
}
func startRecording() throws {
    try press(kVK_ANSI_4, chord)
    try until("overlay") { overlays().count == screens.count }
    try drag(point(patterns[0], 20, 20), point(patterns[0], 320, 220))
    try until("area") { overlays().isEmpty && area() != nil }
    check("nothing is recorded before Record", stopButton() == nil)
    try press(kVK_ANSI_4, chord)
    try untilRecording()
    captured = now()
}
func alive() -> Bool { kill(pid, 0) == 0 }
func button(_ title: String, _ depth: Int = 4) -> AXUIElement? {
    func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }
    func find(_ element: AXUIElement, _ depth: Int) -> AXUIElement? {
        if attribute(element, kAXRoleAttribute) as? String == kAXButtonRole, attribute(element, kAXTitleAttribute) as? String == title { return element }
        guard depth > 0 else { return nil }
        let children = attribute(element, kAXChildrenAttribute) as? [AXUIElement] ?? []
        // Not `lazy`: it asks twice, and the button can be gone the second time.
        for child in children { if let found = find(child, depth - 1) { return found } }
        return nil
    }
    let windows = attribute(AXUIElementCreateApplication(pid), kAXWindowsAttribute) as? [AXUIElement] ?? []
    for window in windows { if let found = find(window, depth) { return found } }
    return nil
}
func dialogTexts() -> [String] {
    func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }
    func texts(_ element: AXUIElement, _ depth: Int) -> [String] {
        let own = attribute(element, kAXRoleAttribute) as? String == kAXStaticTextRole ? attribute(element, kAXValueAttribute) as? String : nil
        let children = depth > 0 ? attribute(element, kAXChildrenAttribute) as? [AXUIElement] ?? [] : []
        return (own.map { [$0] } ?? []) + children.flatMap { texts($0, depth - 1) }
    }
    let windows = attribute(AXUIElementCreateApplication(pid), kAXWindowsAttribute) as? [AXUIElement] ?? []
    return windows.flatMap { texts($0, 4) }
}
func still(_ film: AVAsset, _ time: CMTime) throws -> NSBitmapImageRep {
    let generator = AVAssetImageGenerator(asset: film)
    // Else it answers with the next key frame, up to 2 s later.
    (generator.requestedTimeToleranceBefore, generator.requestedTimeToleranceAfter) = (.zero, .zero)
    let image = NSBitmapImageRep(cgImage: try generator.copyCGImage(at: time, actualTime: nil))
    guard let plain = image.converting(to: .sRGB, renderingIntent: .default) else { throw Stop(why: "unreadable film") }
    return plain
}

func record(core: Bool) throws {
    let border = 5.0
    let scale = patterns[0].backingScaleFactor
    let origin = point(patterns[0], 0, 0)
    /// Without the border, in points of the pattern.
    func inside() -> CGRect? {
        area()?.bounds.insetBy(dx: border, dy: border).offsetBy(dx: -origin.x, dy: -origin.y)
    }
    func near(_ a: CGRect, _ b: CGRect) -> Bool {
        zip([a.minX, a.minY, a.width, a.height], [b.minX, b.minY, b.width, b.height]).allSatisfy { abs($0 - $1) <= 1 }
    }
    let before = items()
    try press(kVK_ANSI_4, chord)
    try until("overlay") { overlays().count == screens.count }
    captured = now()
    try drag(point(patterns[0], 20, 20), point(patterns[0], 320, 220))
    try until("area") { overlays().isEmpty && area() != nil }
    let start = try found("area bounds", 2, inside)
    check("the drag leaves the area", near(start, CGRect(x: 20, y: 20, width: 300, height: 200)), "\(start)")

    var last = start
    if !core {
        try drag(point(patterns[0], 50, 200), point(patterns[0], 90, 230))
        let moved = try found("area moved by its inside", 2) {
            inside().flatMap { near($0, start.offsetBy(dx: 40, dy: 30)) ? $0 : nil }
        }

        let corner = CGPoint(x: origin.x + moved.maxX + 2, y: origin.y + moved.maxY + 2)
        try drag(corner, CGPoint(x: corner.x + 40, y: corner.y + 20))
        let grown = try found("area resized by its corner", 2) {
            inside().flatMap { near($0, CGRect(x: moved.minX, y: moved.minY, width: moved.width + 40, height: moved.height + 20)) ? $0 : nil }
        }

        try press(kVK_RightArrow, .maskShift, to: .area)
        last = try found("area moved ten pixels by Shift+arrow", 2) {
            inside().flatMap { abs($0.minX - grown.minX - 10 / scale) < 0.1 ? $0 : nil }
        }
    }
    check("nothing is recorded before Record", stopButton() == nil && items() == before)

    let red = try control(120)
    try click(CGPoint(x: red.midX, y: red.midY))
    try untilRecording()
    captured = now()
    check("the controls are gone", (try? until("controls", 2) { !windows().contains { $0.pid == pid && $0.layer == 26 } }) != nil)
    let view = patterns[0].contentView as! Pattern
    let clicks = view.clicks
    let centre = CGPoint(x: origin.x + last.midX, y: origin.y + last.midY)
    check("the window below is hit", window(at: centre)?.id == patterns[0].windowNumber)
    try click(centre)
    let hit = try? until("click on the window below", 2) { view.clicks == clicks + 1 }
    check("a click goes through the area", hit != nil)
    let stopAt = captured + 2_000
    try until("two seconds of recorded material", 3) { now() >= stopAt }
    let stop = try found("Stop") { stopButton() }.bounds
    check("Stop is outside the area", !stop.intersects(last.offsetBy(dx: origin.x, dy: origin.y)), "\(stop)")
    let change = clipboard.changeCount
    try click(CGPoint(x: stop.midX, y: stop.midY))
    let file = try found("recording on the clipboard", 20) {
        clipboard.changeCount == change ? nil : (clipboard.readObjects(forClasses: [NSURL.self]) as? [URL])?.first
    }
    ownedClipboard = clipboard.changeCount
    check("one recording is kept", items().subtracting(before).count == 1)

    let film = AVURLAsset(url: file)
    let (x, y) = (Int((last.minX * scale).rounded()), Int((last.minY * scale).rounded()))
    let expected = [last.width, last.height].map { Int(($0 * scale).rounded()) }
    for (name, time) in [("first", CMTime.zero), ("last", film.duration - CMTime(value: 1, timescale: 10))] {
        let image = try still(film, time)
        check("the \(name) frame has the size of the area", zip(expected, [image.pixelsWide, image.pixelsHigh]).allSatisfy { (0...Int(scale)).contains($0 - $1) }, "\(image.pixelsWide)x\(image.pixelsHigh) of \(expected)")
        var (good, all, drift) = (0, 0, [0, 0])
        for row in stride(from: 0, to: image.pixelsHigh, by: 5) {
            for column in stride(from: 0, to: image.pixelsWide, by: 5) {
                var pixel = [Int](repeating: 0, count: 4)
                image.getPixel(&pixel, atX: column, y: row)
                let off = zip(pixel, pattern(column + x, row + y)).map { $0 - $1 }
                all += 1
                guard off.allSatisfy({ abs($0) <= 24 }) else { continue }
                good += 1
                (drift[0], drift[1]) = (drift[0] + off[0], drift[1] + off[1])
            }
        }
        // The pointer and the seams of the pattern are the rest.
        let part = Double(good) / Double(all)
        let shift = drift.map { Double($0) / Double(max(good, 1)) }
        check("the \(name) frame is what lies below the area, without our windows", part > 0.95 && shift.allSatisfy { abs($0) < 5 }, "\(part), off by \(shift)")
    }
}

func discard() throws {
    let before = items()
    try startRecording()
    pause(1)
    try chooseDiscard()
    try until("end of the recording") { stopButton() == nil }
    try until("history without the recording") { items() == before }
    check("discard in the first seconds", alive())
    try startRecording()
    pause(4)
    try chooseDiscard()
    try until("question") { button("Discard") != nil }
    check("the question has the keyboard", (try? until("active PaperShot", 3) { isActive() }) != nil)
    try press(kVK_Escape, to: .papershot)
    try until("end of the question") { button("Discard") == nil }
    check("Esc keeps the recording", alive() && stopButton() != nil && items() != before)
    try chooseDiscard()
    AXUIElementPerformAction(try found("question") { button("Discard") }, kAXPressAction as CFString)
    try until("end of the recording") { stopButton() == nil }
    try until("history without the recording") { items() == before }
    check("Discard in the question discards", alive())
    try startRecording()
    pause(2)
    try press(kVK_ANSI_4, chord)
    _ = try waitForRecording()
    let kept = items().subtracting(before)
    check("Stop keeps the recording", kept.count == 1, "\(kept.count) new")
}

func waitForRecording() throws -> CGRect {
    try found("window of the recording", 20) { windows().first { $0.pid == pid && $0.layer == 0 && $0.bounds.height > 200 } }.bounds
}
func copiedFile(_ act: () throws -> Void) throws -> URL {
    let change = clipboard.changeCount
    try act()
    let file = try found("recording on the clipboard", 20) {
        clipboard.changeCount == change ? nil : (clipboard.readObjects(forClasses: [NSURL.self]) as? [URL])?.first
    }
    ownedClipboard = clipboard.changeCount
    return file
}

func trim() throws {
    try startRecording()
    pause(3)
    let whole = try copiedFile { try press(kVK_ANSI_4, chord) }
    let window = try waitForRecording()
    pause(0.5)
    check("the window of the recording takes the keyboard", isActive())
    // The left handle, beside the button that plays.
    let handle = CGPoint(x: window.minX + 52, y: window.maxY - 28)
    try drag(handle, CGPoint(x: handle.x + window.width / 4, y: handle.y))
    let cut = try copiedFile { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }
    let (length, left) = (AVURLAsset(url: whole).duration.seconds, AVURLAsset(url: cut).duration.seconds)
    check("Copy has the cut", cut != whole && left > 0 && left < length - 0.1, "\(left) of \(length) s")
    try press(kVK_ANSI_Z, .maskCommand, to: .papershot)
    let again = try copiedFile { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }
    let same = try Data(contentsOf: again) == Data(contentsOf: whole)
    check("without the cut Copy has the original", same)
    try closeWindow()
}

func seen() throws {
    let ours = { (window: CGRect) in
        CGRect(x: window.midX - 120, y: window.midY - 60, width: 240, height: 120)
    }
    // Under the window that opens in the middle.
    let room = screens[0].visibleFrame
    let under = show(Pattern(), at: NSRect(x: room.midX - 450, y: room.midY - 300, width: 900, height: 600))
    defer { under.close() }
    try until("large pattern") { window(at: point(under, 40, 40))?.id == under.windowNumber }
    let scale = under.backingScaleFactor
    func of(_ window: CGRect, _ x: Double, _ y: Double) -> CGRect {
        let corner = point(under, x, y), part = ours(window)
        return CGRect(x: (part.minX - corner.x) * scale, y: (part.minY - corner.y) * scale, width: part.width * scale, height: part.height * scale)
    }

    try openOverlays()
    _ = try copied { try drag(point(under, 10, 10), point(under, 210, 130)) }
    let window = try found("window") { isActive() ? opened() : nil }
    try openOverlays()
    let image = try copied { try drag(point(under, 10, 10), point(under, 890, 590)) }.image
    let covered = match(image, Int(10 * scale), Int(10 * scale), in: of(window.bounds, 10, 10))
    let beside = match(image, Int(10 * scale), Int(10 * scale), in: CGRect(x: 0, y: 0, width: 60 * scale, height: 400 * scale))
    check("a screenshot has our window that stood there", covered < 0.9 && beside > 0.99, "unchanged: under it \(covered), beside it \(beside)")
    try until("active PaperShot", 3) { isActive() }
    pause(0.5)
    try closeWindow()

    try comeToFront()
    under.orderFrontRegardless()
    try press(kVK_ANSI_4, chord)
    try until("overlay") { overlays().count == screens.count }
    try drag(point(under, 10, 10), point(under, 890, 560))
    try until("area") { overlays().isEmpty && area() != nil }
    try press(kVK_ANSI_4, chord)
    try untilRecording()
    captured = now()
    let began = now()
    pause(1)
    try openOverlays()
    // The window under the pointer is not shaded.
    mouse(.mouseMoved, point(receiving, 50, 50))
    let shaded = (now() - began) / 1000 + 0.5
    check("Stop is above the selection", stopButton() != nil)
    pause(1)
    _ = try copied { try drag(point(under, 10, 10), point(under, 210, 130)) }
    let editor = try found("window") { isActive() ? opened() : nil }
    pause(0.5)
    let edited = (now() - began) / 1000 + 0.3
    pause(1)
    try closeWindow()
    pause(1)
    let film = AVURLAsset(url: try copiedFile { try press(kVK_ANSI_4, chord) })
    let part = { (at: Double, area: CGRect) in try unchanged(film, at, area, from: 10, scale) }
    let middle = of(editor.bounds, 10, 10)
    let start = try part(0, middle), overlay = try part(shaded, middle), window2 = try part(edited, middle)
    let end = try part(film.duration.seconds - 0.1, middle)
    check("a recording has the selection and the editor, and nothing of itself", start > 0.95 && overlay < 0.6 && window2 < 0.9 && end > 0.95,
        "fixture: at the start \(start), under the selection \(overlay), under the editor \(window2), at the end \(end)")
    _ = try waitForRecording()
    try until("active PaperShot", 3) { isActive() }
    pause(0.4)
    try closeWindow()
    under.close()
    try carried()
}

/// How much of `area`, in pixels of the film, shows the pattern, recorded from the point (`from`, `from`) of it.
func unchanged(_ film: AVAsset, _ at: Double, _ area: CGRect, from: Double, _ scale: Double) throws -> Double {
    let image = try still(film, CMTime(seconds: at, preferredTimescale: 600))
    var (good, all) = (0, 0)
    for y in stride(from: Int(area.minY), to: Int(area.maxY), by: 5) {
        for x in stride(from: Int(area.minX), to: Int(area.maxX), by: 5) {
            var pixel = [Int](repeating: 0, count: 4)
            image.getPixel(&pixel, atX: x, y: y)
            let fixture = pattern(x + Int(from * scale), y + Int(from * scale))
            good += zip(pixel, fixture).allSatisfy { abs($0 - $1) <= 24 } ? 1 : 0
            all += 1
        }
    }
    return Double(good) / Double(all)
}

/// A screenshot from outside of the recorded area, its window carried into the area, drawn on and carried out.
func carried() throws {
    let scale = patterns[0].backingScaleFactor
    let corner = point(patterns[0], 10, 10)
    try comeToFront()
    try press(kVK_ANSI_4, chord)
    try until("overlay") { overlays().count == screens.count }
    try drag(corner, point(patterns[0], 350, 230))
    try until("area") { overlays().isEmpty && area() != nil }
    try press(kVK_ANSI_4, chord)
    try untilRecording()
    captured = now()
    let began = now()
    /// Holds what is on the screen, and tells when in the film.
    func held() -> Double {
        pause(0.6)
        let at = (now() - began) / 1000
        pause(0.6)
        return at
    }
    let bare = held()
    try openOverlays()
    mouse(.mouseMoved, point(receiving, 50, 50))
    let shaded = held()
    _ = try copied { try drag(point(receiving, 20, 20), point(receiving, 220, 140)) }
    let window = try found("window") { isActive() ? opened() : nil }
    pause(0.4)
    let recorded = CGRect(x: corner.x, y: corner.y, width: 340, height: 220)
    check("the window opens outside of the area", !window.bounds.intersects(recorded), "\(window.bounds)")
    let title = CGPoint(x: window.bounds.midX, y: window.bounds.minY + 17)
    func carry(_ from: CGPoint, _ x: Double, _ y: Double) throws {
        try mouseDown(from)
        for step in 1...20 {
            mouse(.leftMouseDragged, CGPoint(x: from.x + x * Double(step) / 20, y: from.y + y * Double(step) / 20))
            pause(0.015)
        }
        mouseUp(CGPoint(x: from.x + x, y: from.y + y))
        pause(0.2)
    }
    try carry(title, -450, -250)
    let inside = try found("window") { opened() }.bounds
    let common = inside.intersection(recorded)
    check("the window is carried into the area", common.width > 200 && common.height > 100, "\(inside)")
    let carriedIn = held()
    try press(kVK_ANSI_L, to: .papershot)
    let line = CGPoint(x: inside.midX - 80, y: inside.minY + 34 + (inside.height - 70) / 2)
    try carry(line, 100, 0)
    let drawn = held()
    try carry(CGPoint(x: title.x - 450, y: title.y - 250), 450, 250)
    let out = held()
    try closeWindow()
    let film = AVURLAsset(url: try copiedFile { try press(kVK_ANSI_4, chord) })
    func pixels(_ area: CGRect) -> CGRect {
        CGRect(x: (area.minX - corner.x) * scale, y: (area.minY - corner.y) * scale, width: area.width * scale, height: area.height * scale)
    }
    let part = { (at: Double) in try unchanged(film, at, pixels(common.insetBy(dx: 8, dy: 8)), from: 10, scale) }
    func red(_ at: Double) throws -> Int {
        let image = try still(film, CMTime(seconds: at, preferredTimescale: 600))
        let area = pixels(CGRect(x: line.x + 10, y: line.y - 2, width: 80, height: 4))
        var count = 0
        for y in Int(area.minY)..<Int(area.maxY) {
            for x in Int(area.minX)..<Int(area.maxX) {
                var pixel = [Int](repeating: 0, count: 4)
                image.getPixel(&pixel, atX: x, y: y)
                count += pixel[0] > 170 && pixel[1] < 90 && pixel[2] < 90 ? 1 : 0
            }
        }
        return count
    }
    let parts = try [bare, shaded, carriedIn, drawn, out].map(part)
    let text = "fixture: \(parts.map { String(format: "%.2f", $0) })"
    check("a recording has the selection over the area", parts[0] > 0.95 && parts[1] < 0.6, text)
    check("a recording has the window carried into the area", parts[2] < 0.6 && parts[3] < 0.6 && parts[4] > 0.95, text)
    let reds = try [red(carriedIn), red(drawn)]
    check("a recording has what is drawn in it", reds[0] < 20 && reds[1] > 200, "red pixels \(reds)")
    _ = try waitForRecording()
}

func annotate() throws {
    try press(kVK_ANSI_6, chord)
    try until("overlay") { overlays().count == screens.count }
    captured = now()
    try drag(point(patterns[0], 20, 20), point(patterns[0], 320, 220))
    try press(kVK_ANSI_O, to: .overlay)
    try drag(point(patterns[0], 60, 60), point(patterns[0], 200, 160))
    // The toolbar begins 8 points from the edge of the display: wider than the room left of the area.
    let menu = CGPoint(x: screens[0].frame.minX + 582, y: point(patterns[0], 0, 220).y + 37)
    try click(menu)
    let above = { windows().contains { $0.pid == pid && $0.layer >= 1000 && $0.bounds.width < 400 } }
    check("the menu of the toolbar is over the overlay", (try? until("menu", 2, above)) != nil)
    try press(kVK_Escape, to: .overlay)
    try until("toolbar menu dismissed", 2) { !above() }
    let before = clipboard.changeCount
    try press(kVK_ANSI_7, chord)
    pause(1)
    check("the screen shortcut leaves the annotation", overlays().count == screens.count && clipboard.changeCount == before)
    let image = try copied { try press(kVK_Return, to: .overlay) }.image
    let offset = 20 * Int(patterns[0].backingScaleFactor)
    let part = match(image, offset, offset)
    check("the copy has the annotation", closed() && image.pixelsWide == 300 * Int(patterns[0].backingScaleFactor) + 1
        && part > 0.8 && part < 0.999, "unchanged \(part)")
}

func files(_ kind: String) -> [String: Date] {
    let folder = URL(fileURLWithPath: "\(home)/Saved/\(kind)")
    let all = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.contentModificationDateKey],
                                                            options: .skipsHiddenFiles)) ?? []
    return Dictionary(uniqueKeysWithValues: all.map {
        ($0.path, (try? $0.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast)
    })
}

func type(_ text: String) throws {
    for letter in text {
        guard isActive() else { throw Stop(why: "the text would go elsewhere") }
        try proceed()
        let units = Array(String(letter).utf16)
        for down in [true, false] {
            let event = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down)!
            event.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
            post(event, [])
        }
        pause(0.005)
    }
}

/// Answers the dialog of Save As… with the folder and the name it proposes. When the answer was given.
@discardableResult
func saveAs(_ kind: String, replaces: Bool = false) throws -> Double {
    // The panel of the system lies deep in its window.
    let save = { button("Save", 12) }
    try press(kVK_ANSI_S, .maskCommand, to: .papershot)
    _ = try found("the dialog of Save As…", 5, save)
    pause(0.5)
    try press(kVK_ANSI_G, [.maskCommand, .maskShift], to: .papershot)
    pause(0.7)
    try type("\(home)/Saved/\(kind)")
    pause(0.7)
    try press(kVK_Return, to: .papershot)
    pause(0.7)
    let answered = now()
    AXUIElementPerformAction(try found("Save", 3, save), kAXPressAction as CFString)
    if replaces {
        AXUIElementPerformAction(try found("Replace", 3) { button("Replace", 12) }, kAXPressAction as CFString)
    }
    try until("the end of the dialog", 5) { save() == nil }
    return answered
}

/// Only Save As… writes to the folder, and over a file only when told to, with the redaction.
func folders() throws {
    /// The only new file, and when it came.
    func new(_ kind: String, since before: [String: Date]) -> (path: String, time: Double)? {
        let start = now()
        guard (try? until("file", 1) { files(kind).count > before.count }) != nil else { return nil }
        let time = now() - start
        let added = Set(files(kind).keys).subtracting(before.keys)
        return added.count == 1 ? (added.first!, time) : nil
    }
    if opened() != nil {
        try until("active PaperShot", 3) { isActive() }
        try closeWindow()
        try comeToFront()
    }
    let pictures = files("Pictures")
    let plain = try captureForEditor()
    check("a capture alone writes nothing to the folder", new("Pictures", since: pictures) == nil)
    let editor = try waitForEditor()
    try press(kVK_ANSI_S, .maskCommand, to: .papershot)
    _ = try found("the dialog of Save As…", 5) { button("Save", 12) }
    try press(kVK_Escape, to: .papershot)
    try until("the end of the dialog", 5) { button("Save", 12) == nil }
    check("Esc in the dialog saves nothing and leaves the Editor", new("Pictures", since: pictures) == nil && opened() != nil && isActive())
    try saveAs("Pictures")
    let picture = new("Pictures", since: pictures)
    let offset = 10 * Int(patterns[0].backingScaleFactor)
    /// `nil`: not there, or half written.
    func image() -> NSBitmapImageRep? {
        picture.flatMap { FileManager.default.contents(atPath: $0.path) }.flatMap(NSBitmapImageRep.init(data:))
    }
    let same = image().map { $0.pixelsWide == plain.pixelsWide && match($0, offset, offset) > 0.99 } == true
    check("Save As… puts it there within a second", same, picture.map { "after \(Int($0.time)) ms" } ?? "\(files("Pictures").keys)")

    pause(0.5)
    try redactMiddle(editor)
    let start = try saveAs("Pictures", replaces: true)
    let middle = { (image: NSBitmapImageRep) in
        match(image, offset, offset, in: CGRect(x: Double(image.pixelsWide) / 2 - 40, y: Double(image.pixelsHigh) / 2 - 20, width: 80, height: 40))
    }
    let replaced = (try? until("redaction in the folder", 3) { image().map { middle($0) < 0.1 } == true }) != nil
    print("OBSERVED redaction in the folder", replaced ? "\(Int(now() - start)) ms after the answer" : "not within 3 s")
    checkRedacted("the file in the folder has the redaction", image(), like: plain)
    pause(0.5)
    try closeWindow()
    let after = files("Pictures").keys.sorted()
    let clear = after.filter { path in
        guard pictures[path] == nil else { return false }
        return FileManager.default.contents(atPath: path).flatMap(NSBitmapImageRep.init(data:)).map { middle($0) > 0.1 } ?? true
    }
    check("no other file is left without it", after.count == pictures.count + 1 && clear.isEmpty, "\(after.map { ($0 as NSString).lastPathComponent })")

    try comeToFront()
    receiver.dropped = []
    let next = try captureForEditor()
    pause(0.5)
    try redactMiddle(try waitForEditor())
    let from = try found("tab") { tab() }.bounds
    try drag(CGPoint(x: from.midX, y: from.midY), point(receiving, 250, 150), into: receiving)
    try until("drop") { !receiver.dropped.isEmpty }
    let dropped = receiver.dropped.first.flatMap { try? Data(contentsOf: $0) }.flatMap(NSBitmapImageRep.init(data:))
    checkRedacted("a drag right after a redaction gives it", dropped, like: next)
    try until("closed window") { opened() == nil }

    try comeToFront()
    let videos = files("Videos"), before = files("Pictures")
    try startRecording()
    pause(1.5)
    let film = try copiedFile { try press(kVK_ANSI_4, chord) }
    _ = try waitForRecording()
    try saveAs("Videos")
    let video = new("Videos", since: videos)
    let sizes = [film.path, video?.path ?? ""].map { (try? FileManager.default.attributesOfItem(atPath: $0))?[.size] as? Int }
    check("Save As… puts a recording there within a second", video != nil && sizes[0] != nil && sizes[0] == sizes[1],
        video.map { "\(Int($0.time)) ms after the dialog, sizes \(sizes)" } ?? "\(files("Videos").keys)")
    check("a recording leaves the pictures alone", files("Pictures").count == before.count)
}

func close() throws {
    func commandW(_ receiver: Receiving) throws { try press(kVK_ANSI_W, .maskCommand, to: receiver) }
    let gone = { (try? until("closed window") { !windows().contains { $0.pid == pid && $0.layer == 0 } }) != nil }
    let plain = try captureForEditor()
    try press(kVK_ANSI_3, chord)
    // It takes the keyboard once more, and drops a key pressed before: another tool would draw.
    pause(0.5)
    try redactMiddle(try waitForEditor())
    try commandW(.papershot)
    check("⌘W closes the Editor", gone())
    check("what was drawn is a redaction, and it is stored", (try? until("mark", 2) { lastMarks() == ["redact"] }) != nil, "\(lastMarks())")
    try press(kVK_ANSI_3, chord)
    _ = try waitForEditor()
    checkRedacted("⌘W keeps the edits of the Editor", try copied { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }.image, like: plain)
    try commandW(.papershot)
    _ = gone()

    try press(kVK_ANSI_8, chord)
    _ = try waitForEditor()
    try commandW(.papershot)
    check("⌘W closes the Library", gone())

    try comeToFront()
    try startRecording()
    pause(2)
    try press(kVK_ANSI_4, chord)
    _ = try waitForRecording()
    try press(kVK_ANSI_3, chord)
    _ = try waitForEditor()
    try commandW(.papershot)
    check("⌘W closes the window of a recording", gone())

    try comeToFront()
    try openOverlays()
    try commandW(.overlay)
    pause(0.5)
    check("⌘W leaves the overlay", overlays().count == screens.count)
    try press(kVK_Escape, to: .overlay)
    check("Esc after ⌘W", closed())
}

func finderIsActive() -> Bool { NSWorkspace.shared.frontmostApplication?.bundleIdentifier == "com.apple.finder" }
func finderWindows() -> [Window] {
    let finder = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.finder").first?.processIdentifier
    return windows().filter { $0.pid == finder && $0.layer == 0 }
}

/// Three saved captures without their windows, the newest first: the item and the file in the folder of each.
func threeCaptures() throws -> [(item: String, file: String)] {
    if opened() != nil {
        try until("active PaperShot", 3) { isActive() }
        try closeWindow()
        try comeToFront()
    }
    var all: [(String, String)] = []
    for _ in 0..<3 {
        let (old, there) = (items(), Set(files("Pictures").keys))
        _ = try captureForEditor()
        let item = try found("item") { items().subtracting(old).first }
        _ = try waitForEditor()
        try saveAs("Pictures")
        let file = try found("file") { Set(files("Pictures").keys).subtracting(there).first }
        all.insert((item, file), at: 0)
        pause(0.4)
        try closeWindow()
        try comeToFront()
    }
    return all
}

/// Its layout, from the top left of the content.
struct LibraryWindow {
    /// Of one capture that is selected, from the right: its links and Upload share a place.
    enum Button: Double { case delete = 16.5, more = 65.5, upload = 128 }
    let bounds: CGRect
    let top: Double
    init() throws {
        bounds = try waitForEditor()
        top = bounds.height - 620
        guard (20...50).contains(top) else { throw Stop(why: "a Library of \(bounds)", code: 1) }
    }
    func click(_ button: Button) throws {
        try clickAt(CGPoint(x: bounds.maxX - 20 - button.rawValue, y: bounds.minY + top + 24))
        pause(0.1)
    }
    /// In the first row, all of one day.
    func choose(_ index: Int) throws {
        let room = bounds.width - 40
        let columns = ((room + 12) / 176).rounded(.down)
        let left = 20 + ((room - columns * 176 + 12) / 2).rounded(.down)
        try clickAt(CGPoint(x: bounds.minX + left + Double(index) * 176 + 82, y: bounds.minY + top + 50 + 32 + 47))
        pause(0.2)
    }
    /// The line above the last, "Delete…".
    func deleteLink() throws { try pick([kVK_UpArrow, kVK_UpArrow]) }
    /// After Copy and Save As….
    func show() throws { try pick([kVK_DownArrow, kVK_DownArrow, kVK_DownArrow]) }
    func pick(_ arrows: [Int]) throws {
        try click(.more)
        pause(0.4)
        for key in arrows + [kVK_Return] {
            try press(key, to: .papershot)
            pause(0.08)
        }
        pause(0.2)
    }
}
func clickAt(_ at: CGPoint) throws { try click(at) }
func openLibrary() throws -> LibraryWindow {
    try press(kVK_ANSI_8, chord)
    let library = try LibraryWindow()
    pause(0.4)
    return library
}

func library() throws {
    let captures = try threeCaptures()
    let wide = try openLibrary()
    var asked = CGSize(width: 300, height: wide.bounds.height)
    var front: CFTypeRef?
    AXUIElementCopyAttributeValue(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute as CFString, &front)
    guard let front else { throw Stop(why: "no window to resize", code: 1) }
    AXUIElementSetAttributeValue(front as! AXUIElement, kAXSizeAttribute as CFString, AXValueCreate(.cgSize, &asked)!)
    pause(0.4)
    let small = try LibraryWindow()
    check("the Library ends at its smallest width", small.bounds.width == 620, "\(small.bounds.size)")

    func shown(_ name: String, _ wanted: [String]) throws {
        let before = Set(finderWindows().map(\.id))
        try small.show()
        let new = try found("window of the Finder", 5) { finderIsActive() ? finderWindows().first { !before.contains($0.id) } : nil }
        pause(0.8)
        let change = clipboard.changeCount
        try press(kVK_ANSI_C, .maskCommand, to: .finder(new.id))
        let chosen = try found("files of the Finder", 3) {
            clipboard.changeCount == change ? nil : clipboard.readObjects(forClasses: [NSURL.self]) as? [URL]
        }
        ownedClipboard = clipboard.changeCount
        let plain = { (url: URL) in url.resolvingSymlinksInPath().path }
        check(name, Set(chosen.map(plain)) == Set(wanted.map { plain(URL(fileURLWithPath: $0)) }) && chosen.count == wanted.count,
            "\(chosen.map(\.lastPathComponent))")
        try press(kVK_ANSI_W, .maskCommand, to: .finder(new.id))
        try until("closed window of the Finder", 3) { !finderWindows().contains { $0.id == new.id } }
        try press(kVK_ANSI_8, chord)
        _ = try waitForEditor()
        pause(0.3)
    }
    try small.choose(1)
    try shown("Show in Finder has the capture chosen", [captures[1].file])
    try small.choose(0)
    for _ in 0..<2 { try press(kVK_RightArrow, .maskShift, to: .papershot) }
    pause(0.2)
    try shown("Show in Finder has all that are chosen", captures.map(\.file))

    // A picture of it, by PaperShot itself: only this window.
    let own = opened()?.id
    try openOverlays()
    let picture = try copied { try click(CGPoint(x: small.bounds.midX, y: small.bounds.maxY - 12)) }
    if let folder = ProcessInfo.processInfo.environment["L2_PICTURES"] {
        try picture.image.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: "\(folder)/library.png"))
        print("OBSERVED picture of the Library in", folder)
    }
    try until("window of the picture") { isActive() && opened().map { $0.id != own } == true }
    captured = now()
    pause(0.4)
    try press(kVK_ANSI_W, .maskCommand, to: .papershot)
    try until("the Library alone") { opened()?.id == own }
    pause(0.3)
    try closeWindow()
}

/// The Trash of macOS refuses what may not be changed.
func refused() throws {
    let old = items()
    _ = try captureForEditor()
    let item = try found("item") { items().subtracting(old).first }
    let editor = try waitForEditor()
    pause(0.5)
    func lock(_ locked: Bool) throws {
        try FileManager.default.setAttributes([.immutable: locked], ofItemAtPath: "\(history)/\(item)")
    }
    let font = NSFont.systemFont(ofSize: 12.5)
    let buttons = ["Copy", "Save As…", "Upload"].map { (($0 as NSString).size(withAttributes: [.font: font]).width + 20).rounded(.up) }
    let trash = CGPoint(x: editor.maxX - 10 - buttons.reduce(0, +) - 7 - 10 - 12, y: editor.minY + 17)
    try lock(true)
    defer { try? lock(false) }
    let window = opened()?.id
    try click(trash)
    let back = (try? until("window again", 3) { isActive() && opened()?.id == window }) != nil
    pause(0.5)
    let takesKeys = (try? copied { try press(kVK_ANSI_C, .maskCommand, to: .papershot) }) != nil
    check("a capture the Trash refuses is back with the keyboard", back && isActive() && takesKeys && items().contains(item))
    try lock(false)
    try click(trash)
    check("the Trash takes it then", (try? until("closed window", 3) { opened() == nil && !items().contains(item) }) != nil)
    check("the keyboard goes back", (try? until("the other application", 3) { !isActive() }) != nil)
}

/// The ticks of the list Filter, which it opens and leaves open.
func filterTicks(_ library: LibraryWindow) throws -> [String] {
    let button = CGPoint(x: library.bounds.maxX - 75, y: library.bounds.minY + library.top + 24)
    try click(button)
    func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }
    return try found("list of the filter", 3) {
        var element: AXUIElement?
        let app = AXUIElementCreateApplication(pid)
        guard AXUIElementCopyElementAtPosition(app, Float(button.x), Float(button.y + 50), &element) == .success, let element,
              attribute(element, kAXRoleAttribute) as? String == kAXMenuItemRole, let menu = attribute(element, kAXParentAttribute) else { return nil }
        let items = attribute(menu as! AXUIElement, kAXChildrenAttribute) as? [AXUIElement] ?? []
        return items.filter { (attribute($0, kAXMenuItemMarkCharAttribute) as? String)?.isEmpty == false }
            .compactMap { attribute($0, kAXTitleAttribute) as? String }
    }
}
func orders() throws {
    _ = try threeCaptures()
    let library = try openLibrary()
    let first = try filterTicks(library)
    check("the list has a filter and an order", first == ["All", "Newest first"], "\(first)")
    try press(kVK_UpArrow, to: .papershot)
    try press(kVK_Return, to: .papershot)
    pause(0.4)
    let largest = try filterTicks(library)
    check("the order changes alone", largest == ["All", "Largest first"], "\(largest)")
    try press(kVK_Escape, to: .papershot)
    pause(0.4)
    try press(kVK_Escape, to: .papershot)
    pause(0.3)
    let last = try filterTicks(library)
    check("Esc goes back to the newest", last == ["All", "Newest first"], "\(last)")
    try press(kVK_Escape, to: .papershot)
    pause(0.4)
    try closeWindow()
}

/// The answer of the server to a link.
func status(_ link: String) -> Int {
    var code: Int?
    let configuration = URLSessionConfiguration.ephemeral
    configuration.timeoutIntervalForRequest = 3
    URLSession(configuration: configuration).dataTask(with: URL(string: link)!) { _, answer, _ in
        let answered = (answer as? HTTPURLResponse)?.statusCode ?? 0
        DispatchQueue.main.async { code = answered }
    }.resume()
    let end = now() + 4000
    while code == nil && now() < end { pause(0.01) }
    return code ?? 0
}

func deletion() throws {
    guard let server else { throw Stop(why: "no server of its own") }
    let captures = try threeCaptures()
    let library = try openLibrary()
    let own = opened()?.id
    var links: [String] = []
    for index in 0..<3 {
        try library.choose(index)
        let change = clipboard.changeCount
        try library.click(.upload)
        links.append(try found("link", 10) {
            clipboard.changeCount == change ? nil : clipboard.string(forType: .string).flatMap { $0.hasPrefix(server) && !links.contains($0) ? $0 : nil }
        })
        ownedClipboard = clipboard.changeCount
        check("an upload from the Library opens no window", isActive() && opened()?.id == own)
        pause(0.3)
    }
    check("each capture has a link that opens", Set(links).count == 3 && links.allSatisfy { status($0) == 200 })
    pause(0.5)

    func uploads(_ item: String) -> Int {
        let data = FileManager.default.contents(atPath: "\(history)/\(item)/meta.json")
        let meta = data.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
        return (meta?["uploads"] as? [Any])?.count ?? -1
    }
    /// Opens the question by `ask`; Esc and Return leave everything; then `answer` is pressed.
    func question(_ name: String, _ ask: () throws -> Void, _ wanted: [String], _ answer: String, link: String) throws {
        let before = items(), folder = Set(files("Pictures").keys)
        for (key, code) in [("Esc", kVK_Escape), ("Return", kVK_Return)] {
            try ask()
            try until("question", 5) { button(answer) != nil }
            pause(0.4)
            if code == kVK_Escape {
                check("\(name): its buttons", wanted.allSatisfy { button($0) != nil })
                print("OBSERVED", dialogTexts().joined(separator: " | ").replacingOccurrences(of: "\n", with: " / "))
            }
            try press(code, to: .papershot)
            try until("end of the question", 3) { button(answer) == nil }
            pause(0.4)
            check("\(name): \(key) deletes nothing", items() == before && Set(files("Pictures").keys) == folder && status(link) == 200)
        }
        try ask()
        AXUIElementPerformAction(try found("question", 5) { button(answer) }, kAXPressAction as CFString)
        try until("end of the question", 3) { button(answer) == nil }
    }
    func gone(_ capture: (item: String, file: String)) -> Bool {
        (try? until("deleted capture", 5) { !items().contains(capture.item) }) != nil && files("Pictures")[capture.file] != nil
    }

    try library.choose(1)
    try question("Delete Link", library.deleteLink, ["Delete Link", "Cancel"], "Delete Link", link: links[1])
    check("Delete Link: the link is gone from the server", (try? until("404", 5) { status(links[1]) == 404 }) != nil)
    let forgotten = (try? until("capture without a link", 3) { uploads(captures[1].item) == 0 }) != nil
    check("Delete Link: the capture stays", forgotten && items().contains(captures[1].item) && files("Pictures")[captures[1].file] != nil)
    pause(0.3)

    let three = ["Delete Local Copy", "Delete Local and Cloud", "Cancel"]
    try library.choose(0)
    try question("Delete", { try library.click(.delete) }, three, "Delete Local Copy", link: links[0])
    check("Delete Local Copy: the capture is gone, the link opens", gone(captures[0]) && status(links[0]) == 200)
    pause(0.5)
    // The deleted one is a card of the cloud now, before the others: it has the time of its upload.
    try library.choose(2)
    try question("Delete", { try library.click(.delete) }, three, "Delete Local and Cloud", link: links[2])
    check("Delete Local and Cloud: both are gone", gone(captures[2]) && (try? until("404", 5) { status(links[2]) == 404 }) != nil)
    check("the other capture and the other link stay", items().contains(captures[1].item) && status(links[0]) == 200)
    pause(0.3)
    try closeWindow()
}

func latency() throws {
    var (opening, copying, showing): ([Double], [Double], [Double]) = ([], [], [])
    var load = [Double](repeating: 0, count: 3)
    getloadavg(&load, 3)
    for _ in 0..<latencySamples {
        opening.append(try openOverlays())
        let old = opened()?.id
        let before = clipboard.changeCount
        try drag(point(patterns[0], 0, 0), point(patterns[0], 499, 299))
        let released = now()
        var (copiedAt, shownAt): (Double?, Double?)
        try until("image and window") {
            if copiedAt == nil && clipboard.changeCount != before && clipboard.types?.contains(.png) == true {
                copiedAt = now()
                ownedClipboard = clipboard.changeCount
            }
            if shownAt == nil && opened().map({ $0.id != old }) == true {
                shownAt = now()
            }
            return copiedAt != nil && shownAt != nil
        }
        copying.append(copiedAt! - released)
        showing.append(shownAt! - released)
        try until("closed overlay") { overlays().isEmpty }
    }
    for (name, times, limit) in [("shortcut to overlay", opening.sorted(), 120.0), ("release to image", copying.sorted(), 150.0),
                                ("release to window", showing.sorted(), 300.0)] {
        let maximum = times.last!
        let text = String(format: "median %.0f, max %.0f of %.0f ms (n=%d) at load %.1f",
                          (times[4] + times[5]) / 2, maximum, limit, times.count, load[0])
        if maximum > limit && load[0] > 8 {
            print("UNDECIDED", name, text)
            undecided = true
        } else { check(name, maximum <= limit, text) }
    }
}

let before = NSWorkspace.shared.frontmostApplication
let pointer = CGEvent(source: nil)!.location
let startingClipboard = clipboard.changeCount
let saved: [NSPasteboardItem] = (clipboard.pasteboardItems ?? []).map { old in
    let item = NSPasteboardItem()
    for type in old.types { old.data(forType: type).map { _ = item.setData($0, forType: type) } }
    return item
}
func finish(_ code: Int32) -> Never {
    releaseHeld()
    if takenOver && !patterns.isEmpty {
        // At once: ending PaperShot takes seconds.
        CGWarpMouseCursorPosition(pointer)
        (patterns + [receiving]).forEach { $0.orderOut(nil) }
        before?.activate()
    }
    if let papershot {
        // Ended soon after a launch or a capture, it makes macOS ask for the permission again.
        pause(max(0, launched + 3500 - now(), captured + 2500 - now()) / 1000)
        if !papershot.isTerminated { kill(pid, SIGTERM) }
        for _ in 0..<60 where !papershot.isTerminated { pause(0.05) }
        if !papershot.isTerminated { kill(pid, SIGKILL) }
        for _ in 0..<60 where !papershot.isTerminated { pause(0.05) }
    }
    if clipboard.changeCount == ownedClipboard && ownedClipboard != startingClipboard {
        clipboard.clearContents()
        if !saved.isEmpty { clipboard.writeObjects(saved) }
    }
    if !takenOver && !patterns.isEmpty {
        CGWarpMouseCursorPosition(pointer)
        before?.activate()
        pause(0.2)
    }
    let elapsed = (now() - began) / 1000
    print(String(format: "TOTAL %.2f s", elapsed))
    if names.allSatisfy({ $0.hasSuffix("-core") }) && elapsed > 45 {
        print("Core time over 45 s")
    }
    exit(code)
}

let scenarios: [String: () throws -> Void] = [
    "capture": { try capture(core: false) }, "capture-core": { try capture(core: true) },
    "window": { try isolatedWindow(core: false) }, "window-core": { try isolatedWindow(core: true) },
    "drag": { try dragOut(core: false) }, "drag-core": { try dragOut(core: true) },
    "record": { try record(core: false) }, "record-core": { try record(core: true) },
    "latency": latency, "editor": editor, "switching": switching, "crop": crop, "zoom": zoom, "trim": trim,
    "discard": discard, "annotate": annotate, "seen": seen, "folders": folders, "close": close,
    "library": library, "deletion": deletion, "refused": refused, "orders": orders,
]
let names = arguments.dropFirst(4)
guard names.allSatisfy({ scenarios[$0] != nil }) else { print("unknown scenario"); exit(2) }
do {
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    if session?["CGSSessionScreenIsLocked"] != nil { throw Stop(why: "the screen is locked") }
    try refuseForeignWindows()
    try watchForUser()
    guard AXIsProcessTrusted() else { throw Stop(why: "no accessibility access") }
    showTestWindows()
    try launch()
    for name in names {
        print("START \(name)")
        let start = now()
        try comeToFront()
        try scenarios[name]!()
        try proceed()
        print(String(format: "END %@ %.2f s", name, (now() - start) / 1000))
    }
    try refuseForeignWindows()
    finish(failed ? 1 : undecided ? 4 : 0)
} catch {
    let stop = error as? Stop
    print("STOPPED:", stop?.why ?? "\(error)")
    print("alive \(alive()), dialogs: \(dialogTexts()), windows:", windows().filter { $0.pid == pid }.map { "\($0.layer): \($0.bounds)" })
    finish(stop?.code ?? 3)
}
