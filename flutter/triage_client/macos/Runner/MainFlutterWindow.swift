import Cocoa
import CoreVideo
import Darwin
import FlutterMacOS

class MainFlutterWindow: NSWindow {
  private var office3DPlugin: Office3DTexturePlugin?

  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)

    RegisterGeneratedPlugins(registry: flutterViewController)
    office3DPlugin = Office3DTexturePlugin.register(with: flutterViewController)

    super.awakeFromNib()
  }
}

private final class WgpuOfficeLibrary {
  typealias CreateFn = @convention(c) (
    UInt32,
    UInt32,
    (@convention(c) (UnsafeMutableRawPointer?) -> Void)?,
    UnsafeMutableRawPointer?
  ) -> UnsafeMutableRawPointer?
  typealias DestroyFn = @convention(c) (UnsafeMutableRawPointer?) -> Void
  typealias SetPausedFn = @convention(c) (UnsafeMutableRawPointer?, Bool) -> Void
  typealias ResizeFn = @convention(c) (UnsafeMutableRawPointer?, UInt32, UInt32) -> Void
  typealias UpdateStateFn = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<UInt8>?, UInt
  ) -> Bool
  typealias OrbitFn = @convention(c) (UnsafeMutableRawPointer?, Float, Float) -> Void
  typealias ZoomFn = @convention(c) (UnsafeMutableRawPointer?, Float) -> Void
  typealias ResetCameraFn = @convention(c) (UnsafeMutableRawPointer?) -> Void
  typealias HitTestFn = @convention(c) (
    UnsafeMutableRawPointer?, Float, Float, Float, Float, UnsafeMutablePointer<UInt8>?, UInt
  ) -> UInt
  typealias ClearHoverFn = @convention(c) (UnsafeMutableRawPointer?) -> Void
  typealias FocusTargetFn = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<UInt8>?, UInt
  ) -> Bool
  typealias LatestSizeFn = @convention(c) (
    UnsafeMutableRawPointer?, UnsafeMutablePointer<UInt32>?, UnsafeMutablePointer<UInt32>?
  ) -> Bool
  typealias CopyFrameFn = @convention(c) (
    UnsafeMutableRawPointer?, UnsafeMutablePointer<UInt8>?, UInt, UInt32, UInt32
  ) -> UInt64
  typealias CopyLabelsFn = @convention(c) (
    UnsafeMutableRawPointer?, UnsafeMutablePointer<UInt8>?, UInt
  ) -> UInt

  static let shared: WgpuOfficeLibrary? = WgpuOfficeLibrary.load()

  let create: CreateFn
  let destroy: DestroyFn
  let setPaused: SetPausedFn
  let resize: ResizeFn
  let updateState: UpdateStateFn
  let orbit: OrbitFn
  let zoom: ZoomFn
  let resetCamera: ResetCameraFn
  let hitTest: HitTestFn
  let setHover: HitTestFn?
  let clearHover: ClearHoverFn?
  let focusTarget: FocusTargetFn?
  let latestSize: LatestSizeFn
  let copyFrame: CopyFrameFn
  let copyLabels: CopyLabelsFn

  private init?(handle: UnsafeMutableRawPointer) {
    func sym<T>(_ name: String) -> T? {
      guard let ptr = dlsym(handle, name) else { return nil }
      return unsafeBitCast(ptr, to: T.self)
    }
    guard
      let create: CreateFn = sym("triage_office_create"),
      let destroy: DestroyFn = sym("triage_office_destroy"),
      let setPaused: SetPausedFn = sym("triage_office_set_paused"),
      let resize: ResizeFn = sym("triage_office_resize"),
      let updateState: UpdateStateFn = sym("triage_office_update_state"),
      let orbit: OrbitFn = sym("triage_office_orbit"),
      let zoom: ZoomFn = sym("triage_office_zoom"),
      let resetCamera: ResetCameraFn = sym("triage_office_reset_camera"),
      let hitTest: HitTestFn = sym("triage_office_hit_test"),
      let latestSize: LatestSizeFn = sym("triage_office_latest_frame_size"),
      let copyFrame: CopyFrameFn = sym("triage_office_copy_latest_frame"),
      let copyLabels: CopyLabelsFn = sym("triage_office_copy_latest_labels")
    else {
      dlclose(handle)
      return nil
    }
    self.create = create
    self.destroy = destroy
    self.setPaused = setPaused
    self.resize = resize
    self.updateState = updateState
    self.orbit = orbit
    self.zoom = zoom
    self.resetCamera = resetCamera
    self.hitTest = hitTest
    self.setHover = sym("triage_office_set_hover")
    self.clearHover = sym("triage_office_clear_hover")
    self.focusTarget = sym("triage_office_focus_target")
    self.latestSize = latestSize
    self.copyFrame = copyFrame
    self.copyLabels = copyLabels
  }

  private static func load() -> WgpuOfficeLibrary? {
    var candidates: [String] = []
    if let frameworks = Bundle.main.privateFrameworksPath {
      candidates.append("\(frameworks)/libtriage_office_wgpu.dylib")
    }
    candidates.append(
      "\(Bundle.main.bundlePath)/Contents/Frameworks/libtriage_office_wgpu.dylib"
    )
#if DEBUG
    var probe = Bundle.main.bundleURL
    for _ in 0..<8 {
      probe = probe.deletingLastPathComponent()
      let devPath = probe.appendingPathComponent(
        "office-wgpu/target/release/libtriage_office_wgpu.dylib"
      ).path
      candidates.append(devPath)
    }
#endif

    for path in candidates {
      if let handle = dlopen(path, RTLD_NOW | RTLD_LOCAL),
        let lib = WgpuOfficeLibrary(handle: handle)
      {
        return lib
      }
    }
    return nil
  }
}

private func onOfficeFrameReady(_ userData: UnsafeMutableRawPointer?) {
  guard let userData else { return }
  let session = Unmanaged<OfficeTextureSession>.fromOpaque(userData).takeUnretainedValue()
  session.notifyFrameReady()
}

private final class OfficeTextureSession: NSObject, FlutterTexture {
  private let lib: WgpuOfficeLibrary
  private let registry: FlutterTextureRegistry
  private let channel: FlutterMethodChannel
  private var handle: UnsafeMutableRawPointer?
  var textureId: Int64 = -1

  private let notifyLock = NSLock()
  private var frameNotifyPending = false
  private var lastPushedLabels = ""

  private let handleLock = NSLock()
  private let bufferLock = NSLock()
  private var pixelBuffers: [CVPixelBuffer] = []
  private var bufferWidth: UInt32 = 0
  private var bufferHeight: UInt32 = 0
  private var nextBufferIndex = 0
  private var lastCopiedSeq: UInt64 = 0

  init?(
    lib: WgpuOfficeLibrary,
    registry: FlutterTextureRegistry,
    channel: FlutterMethodChannel,
    width: UInt32,
    height: UInt32
  ) {
    self.lib = lib
    self.registry = registry
    self.channel = channel
    super.init()

    let selfPtr = Unmanaged.passUnretained(self).toOpaque()
    notifyLock.lock()
    defer { notifyLock.unlock() }
    guard let created = lib.create(width, height, onOfficeFrameReady, selfPtr) else {
      return nil
    }
    self.handle = created
    self.textureId = registry.register(self)
  }

  private func copyUtf8String(
    initialCapacity: Int,
    maxCapacity: Int = 4 * 1024 * 1024,
    _ writer: (UnsafeMutablePointer<UInt8>?, UInt) -> UInt
  ) -> String? {
    var cap = initialCapacity
    var buf = [UInt8](repeating: 0, count: cap)
    var count = Int(
      buf.withUnsafeMutableBytes { raw in
        writer(raw.bindMemory(to: UInt8.self).baseAddress, UInt(raw.count))
      }
    )
    guard count > 0 else { return nil }
    if count > cap {
      guard count <= maxCapacity else { return nil }
      cap = count
      buf = [UInt8](repeating: 0, count: cap)
      count = Int(
        buf.withUnsafeMutableBytes { raw in
          writer(raw.bindMemory(to: UInt8.self).baseAddress, UInt(raw.count))
        }
      )
      guard count > 0 && count <= cap else { return nil }
    }
    return String(bytes: buf.prefix(count), encoding: .utf8)
  }

  func notifyFrameReady() {
    notifyLock.lock()
    if frameNotifyPending || handle == nil {
      notifyLock.unlock()
      return
    }
    frameNotifyPending = true
    notifyLock.unlock()

    DispatchQueue.main.async { [weak self] in
      guard let self else { return }
      self.notifyLock.lock()
      self.frameNotifyPending = false
      let alive = self.handle != nil
      self.notifyLock.unlock()
      guard alive, self.textureId >= 0 else { return }

      self.registry.textureFrameAvailable(self.textureId)
      self.pushLatestLabelsIfChanged()
    }
  }

  private func pushLatestLabelsIfChanged() {
    guard let handle else { return }
    var w: UInt32 = 0
    var h: UInt32 = 0
    guard lib.latestSize(handle, &w, &h), w > 0, h > 0 else { return }

    guard let json = copyUtf8String(initialCapacity: 65536, { ptr, cap in
      lib.copyLabels(handle, ptr, cap)
    }) else {
      return
    }
    if json != lastPushedLabels {
      lastPushedLabels = json
      channel.invokeMethod(
        "labelsUpdated",
        arguments: [
          "width": Int(w),
          "height": Int(h),
          "labels": json,
        ]
      )
    }
  }

  func copyPixelBuffer() -> Unmanaged<CVPixelBuffer>? {
    handleLock.lock()
    defer { handleLock.unlock() }
    guard let handle else { return nil }
    var w: UInt32 = 0
    var h: UInt32 = 0
    guard lib.latestSize(handle, &w, &h), w > 0, h > 0 else { return nil }

    // Keep lock order handleLock -> bufferLock consistent (dispose does not acquire bufferLock).
    bufferLock.lock()
    defer { bufferLock.unlock() }

    if pixelBuffers.count < 2 || bufferWidth != w || bufferHeight != h {
      guard let b0 = makePixelBuffer(width: Int(w), height: Int(h)),
        let b1 = makePixelBuffer(width: Int(w), height: Int(h))
      else {
        return nil
      }
      pixelBuffers = [b0, b1]
      bufferWidth = w
      bufferHeight = h
      nextBufferIndex = 0
      lastCopiedSeq = 0
    }

    let pixelBuffer = pixelBuffers[nextBufferIndex]
    CVPixelBufferLockBaseAddress(pixelBuffer, [])
    defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, []) }

    guard let baseAddress = CVPixelBufferGetBaseAddress(pixelBuffer) else {
      return nil
    }
    let bytesPerRow = UInt(CVPixelBufferGetBytesPerRow(pixelBuffer))
    let seq = lib.copyFrame(
      handle,
      baseAddress.assumingMemoryBound(to: UInt8.self),
      bytesPerRow,
      w,
      h
    )
    if seq == 0 {
      return nil
    }
    lastCopiedSeq = seq
    nextBufferIndex = (nextBufferIndex + 1) % pixelBuffers.count
    return Unmanaged.passRetained(pixelBuffer)
  }

  private func makePixelBuffer(width: Int, height: Int) -> CVPixelBuffer? {
    var pixelBuffer: CVPixelBuffer?
    let attrs: [CFString: Any] = [
      kCVPixelBufferIOSurfacePropertiesKey: [:],
      kCVPixelBufferMetalCompatibilityKey: true,
    ]
    let status = CVPixelBufferCreate(
      kCFAllocatorDefault,
      width,
      height,
      kCVPixelFormatType_32BGRA,
      attrs as CFDictionary,
      &pixelBuffer
    )
    guard status == kCVReturnSuccess else { return nil }
    return pixelBuffer
  }

  func setPaused(_ paused: Bool) {
    guard let handle else { return }
    lib.setPaused(handle, paused)
  }

  func resize(width: UInt32, height: UInt32) {
    guard let handle, width > 0, height > 0 else { return }
    lib.resize(handle, width, height)
  }

  func updateState(json: String) {
    guard let handle, let data = json.data(using: .utf8), !data.isEmpty else { return }
    _ = data.withUnsafeBytes { raw in
      lib.updateState(handle, raw.bindMemory(to: UInt8.self).baseAddress, UInt(data.count))
    }
  }

  func orbit(dx: Float, dy: Float) {
    guard let handle else { return }
    lib.orbit(handle, dx, dy)
  }

  func zoom(delta: Float) {
    guard let handle else { return }
    lib.zoom(handle, delta)
  }

  func resetCamera() {
    guard let handle else { return }
    lib.resetCamera(handle)
  }

  func hitTest(x: Float, y: Float, viewportW: Float, viewportH: Float) -> String? {
    guard let handle else { return nil }
    return copyUtf8String(initialCapacity: 512) { ptr, cap in
      lib.hitTest(handle, x, y, viewportW, viewportH, ptr, cap)
    }
  }

  func setHover(x: Float, y: Float, viewportW: Float, viewportH: Float) -> String? {
    guard let handle, let setHoverFn = lib.setHover else { return nil }
    return copyUtf8String(initialCapacity: 512) { ptr, cap in
      setHoverFn(handle, x, y, viewportW, viewportH, ptr, cap)
    }
  }

  func clearHover() {
    guard let handle, let clearHoverFn = lib.clearHover else { return }
    clearHoverFn(handle)
  }

  func focusTarget(id: String) {
    guard let handle, let focusTargetFn = lib.focusTarget else { return }
    if id.isEmpty {
      _ = focusTargetFn(handle, nil, 0)
      return
    }
    guard let data = id.data(using: .utf8) else { return }
    _ = data.withUnsafeBytes { raw in
      focusTargetFn(handle, raw.bindMemory(to: UInt8.self).baseAddress, UInt(data.count))
    }
  }

  func latestLabelsPayload() -> [String: Any]? {
    guard let handle else { return nil }
    var w: UInt32 = 0
    var h: UInt32 = 0
    guard lib.latestSize(handle, &w, &h), w > 0, h > 0 else { return nil }
    guard let json = copyUtf8String(initialCapacity: 65536, { ptr, cap in
      lib.copyLabels(handle, ptr, cap)
    }) else {
      return nil
    }
    return [
      "width": Int(w),
      "height": Int(h),
      "labels": json,
    ]
  }

  func dispose() {
    handleLock.lock()
    notifyLock.lock()
    let deadHandle = handle
    handle = nil
    notifyLock.unlock()
    handleLock.unlock()

    if textureId >= 0 {
      registry.unregisterTexture(textureId)
      textureId = -1
    }
    if let deadHandle {
      // Joins background render thread before returning so callbacks cannot fire after this.
      lib.destroy(deadHandle)
    }
  }

  deinit {
    dispose()
  }
}

final class Office3DTexturePlugin: NSObject {
  private let registry: FlutterTextureRegistry
  private let channel: FlutterMethodChannel
  private var session: OfficeTextureSession?

  private init(registry: FlutterTextureRegistry, channel: FlutterMethodChannel) {
    self.registry = registry
    self.channel = channel
    super.init()
  }

  deinit {
    channel.setMethodCallHandler(nil)
    session?.dispose()
    session = nil
  }

  static func register(with controller: FlutterViewController) -> Office3DTexturePlugin {
    let registrar = controller.registrar(forPlugin: "Office3DTexturePlugin")
    let channel = FlutterMethodChannel(
      name: "triage/office_3d_texture",
      binaryMessenger: registrar.messenger
    )
    let plugin = Office3DTexturePlugin(registry: registrar.textures, channel: channel)
    channel.setMethodCallHandler { [weak plugin] call, result in
      plugin?.handle(call, result: result)
    }
    return plugin
  }

  private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let args = call.arguments as? [String: Any] ?? [:]
    switch call.method {
    case "create":
      session?.dispose()
      session = nil
      guard let lib = WgpuOfficeLibrary.shared else {
        result(["available": false])
        return
      }
      let width = UInt32(max(64, (args["width"] as? Int) ?? 800))
      let height = UInt32(max(64, (args["height"] as? Int) ?? 520))
      guard
        let created = OfficeTextureSession(
          lib: lib,
          registry: registry,
          channel: channel,
          width: width,
          height: height
        )
      else {
        result(["available": false])
        return
      }
      session = created
      result(["available": true, "textureId": created.textureId])

    case "dispose":
      session?.dispose()
      session = nil
      result(nil)

    case "setPaused":
      session?.setPaused((args["paused"] as? Bool) ?? false)
      result(nil)

    case "resize":
      let w = UInt32(max(0, (args["width"] as? Int) ?? 0))
      let h = UInt32(max(0, (args["height"] as? Int) ?? 0))
      session?.resize(width: w, height: h)
      result(nil)

    case "updateState":
      if let json = args["json"] as? String {
        session?.updateState(json: json)
      }
      result(nil)

    case "orbit":
      let dx = Float((args["dx"] as? Double) ?? 0.0)
      let dy = Float((args["dy"] as? Double) ?? 0.0)
      session?.orbit(dx: dx, dy: dy)
      result(nil)

    case "zoom":
      let delta = Float((args["delta"] as? Double) ?? 0.0)
      session?.zoom(delta: delta)
      result(nil)

    case "resetCamera":
      session?.resetCamera()
      result(nil)

    case "hitTest":
      let x = Float((args["x"] as? Double) ?? 0.0)
      let y = Float((args["y"] as? Double) ?? 0.0)
      let vw = Float((args["viewportW"] as? Double) ?? 1.0)
      let vh = Float((args["viewportH"] as? Double) ?? 1.0)
      result(session?.hitTest(x: x, y: y, viewportW: vw, viewportH: vh))

    case "setHover":
      let x = Float((args["x"] as? Double) ?? 0.0)
      let y = Float((args["y"] as? Double) ?? 0.0)
      let vw = Float((args["viewportW"] as? Double) ?? 1.0)
      let vh = Float((args["viewportH"] as? Double) ?? 1.0)
      result(session?.setHover(x: x, y: y, viewportW: vw, viewportH: vh))

    case "clearHover":
      session?.clearHover()
      result(nil)

    case "focusTarget":
      let targetId = (args["targetId"] as? String) ?? ""
      session?.focusTarget(id: targetId)
      result(nil)

    case "latestLabels":
      result(session?.latestLabelsPayload())

    default:
      result(FlutterMethodNotImplemented)
    }
  }
}
