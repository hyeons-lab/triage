package com.hyeonslab.triage_client

import android.os.Handler
import android.os.Looper
import android.view.Surface
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.max
import kotlin.math.roundToInt

private const val MAX_OFFSCREEN_EDGE = 1280

internal object Office3DNative {
  interface FrameCallback {
    fun onFramePresented(width: Int, height: Int, labelsJson: String?)
  }

  val isLoaded: Boolean by lazy {
    try {
      System.loadLibrary("triage_office_wgpu")
      true
    } catch (_: UnsatisfiedLinkError) {
      false
    }
  }

  @JvmStatic
  external fun nativeCreate(width: Int, height: Int, callback: FrameCallback): Long

  @JvmStatic
  external fun nativeDestroy(handle: Long)

  @JvmStatic
  external fun nativeAttachSurface(handle: Long, surface: Surface, width: Int, height: Int): Boolean

  @JvmStatic
  external fun nativeDetachSurface(handle: Long)

  @JvmStatic
  external fun nativeSetPaused(handle: Long, paused: Boolean)

  @JvmStatic
  external fun nativeResize(handle: Long, width: Int, height: Int)

  @JvmStatic
  external fun nativeUpdateState(handle: Long, json: String): Boolean

  @JvmStatic
  external fun nativeOrbit(handle: Long, dx: Float, dy: Float)

  @JvmStatic
  external fun nativeZoom(handle: Long, delta: Float)

  @JvmStatic
  external fun nativeResetCamera(handle: Long)

  @JvmStatic
  external fun nativeHitTest(
    handle: Long,
    x: Float,
    y: Float,
    viewportW: Float,
    viewportH: Float,
  ): String?

  @JvmStatic
  external fun nativeSetHover(
    handle: Long,
    x: Float,
    y: Float,
    viewportW: Float,
    viewportH: Float,
  ): String?

  @JvmStatic
  external fun nativeClearHover(handle: Long)

  @JvmStatic
  external fun nativeFocusTarget(handle: Long, targetId: String)

  @JvmStatic
  external fun nativeLatestLabelsJson(handle: Long): String?
}

private fun clampDimensions(width: Int, height: Int): Pair<Int, Int> {
  var w = max(64, width)
  var h = max(64, height)
  val maxEdge = max(w, h)
  if (maxEdge > MAX_OFFSCREEN_EDGE) {
    val scale = MAX_OFFSCREEN_EDGE.toDouble() / maxEdge.toDouble()
    w = max(64, (w * scale).roundToInt())
    h = max(64, (h * scale).roundToInt())
  }
  return Pair(w, h)
}

private class OfficeTextureSession private constructor(
  private val producer: TextureRegistry.SurfaceProducer,
  private val channel: MethodChannel,
  initialWidth: Int,
  initialHeight: Int,
) {
  private val mainHandler = Handler(Looper.getMainLooper())
  private val disposed = AtomicBoolean(false)
  private val notifyPending = AtomicBoolean(false)
  private val labelsLock = Any()
  private val surfaceLock = Any()

  private var handle: Long = 0L
  private var width: Int = initialWidth
  private var height: Int = initialHeight
  private var latestW: Int = initialWidth
  private var latestH: Int = initialHeight
  private var pendingLabelsJson: String? = null
  private var attachedSurface: Surface? = null

  val textureId: Long
    get() = producer.id()

  companion object {
    fun create(
      registry: TextureRegistry,
      channel: MethodChannel,
      requestedWidth: Int,
      requestedHeight: Int,
    ): OfficeTextureSession? {
      if (!Office3DNative.isLoaded) return null
      val (w, h) = clampDimensions(requestedWidth, requestedHeight)
      val producer = registry.createSurfaceProducer()
      producer.setSize(w, h)
      val session = OfficeTextureSession(producer, channel, w, h)
      if (!session.start()) {
        session.dispose()
        return null
      }
      return session
    }
  }

  private val frameCallback = object : Office3DNative.FrameCallback {
    override fun onFramePresented(width: Int, height: Int, labelsJson: String?) {
      if (disposed.get()) return
      synchronized(labelsLock) {
        latestW = width
        latestH = height
        if (labelsJson != null) {
          pendingLabelsJson = labelsJson
        }
      }
      if (notifyPending.compareAndSet(false, true)) {
        mainHandler.post {
          notifyPending.set(false)
          if (disposed.get()) return@post
          producer.scheduleFrame()
          val payload = synchronized(labelsLock) {
            val next = pendingLabelsJson
            pendingLabelsJson = null
            if (next != null && latestW > 0 && latestH > 0) {
              mapOf("width" to latestW, "height" to latestH, "labels" to next)
            } else {
              null
            }
          }
          if (payload != null) {
            channel.invokeMethod("labelsUpdated", payload)
          }
        }
      }
    }
  }

  private val surfaceCallback = object : TextureRegistry.SurfaceProducer.Callback {
    override fun onSurfaceAvailable() {
      attachCurrentSurface()
    }

    override fun onSurfaceCleanup() {
      detachCurrentSurface()
    }
  }

  private fun start(): Boolean {
    val created = Office3DNative.nativeCreate(width, height, frameCallback)
    if (created == 0L) {
      return false
    }
    handle = created
    producer.setCallback(surfaceCallback)
    attachCurrentSurface()
    return true
  }

  private fun attachCurrentSurface() {
    if (disposed.get() || handle == 0L) return
    val surface = producer.surface
    if (!surface.isValid) return
    synchronized(surfaceLock) {
      if (disposed.get() || handle == 0L) return
      if (attachedSurface === surface) return
      producer.setSize(width, height)
      if (Office3DNative.nativeAttachSurface(handle, surface, width, height)) {
        attachedSurface = surface
      }
    }
  }

  private fun detachCurrentSurface() {
    synchronized(surfaceLock) {
      attachedSurface = null
      if (handle != 0L) {
        Office3DNative.nativeDetachSurface(handle)
      }
    }
  }

  fun setPaused(paused: Boolean) {
    if (handle != 0L) {
      Office3DNative.nativeSetPaused(handle, paused)
    }
  }

  fun resize(requestedWidth: Int, requestedHeight: Int) {
    if (requestedWidth <= 0 || requestedHeight <= 0 || handle == 0L) return
    val (cw, ch) = clampDimensions(requestedWidth, requestedHeight)
    synchronized(surfaceLock) {
      if (disposed.get() || handle == 0L) return
      if (cw == width && ch == height) return
      width = cw
      height = ch
      producer.setSize(cw, ch)
      // ImageReaderSurfaceProducer allocates a new Surface lazily on producer.surface
      // after setSize(); re-attach so wgpu recreates its swapchain against the new queue.
      val nextSurface = producer.surface
      if (nextSurface.isValid && nextSurface !== attachedSurface) {
        attachedSurface = null
        Office3DNative.nativeDetachSurface(handle)
        if (Office3DNative.nativeAttachSurface(handle, nextSurface, cw, ch)) {
          attachedSurface = nextSurface
        }
      } else {
        Office3DNative.nativeResize(handle, cw, ch)
      }
    }
  }

  fun updateState(json: String) {
    if (handle != 0L && json.isNotEmpty()) {
      Office3DNative.nativeUpdateState(handle, json)
    }
  }

  fun orbit(dx: Float, dy: Float) {
    if (handle != 0L) {
      Office3DNative.nativeOrbit(handle, dx, dy)
    }
  }

  fun zoom(delta: Float) {
    if (handle != 0L) {
      Office3DNative.nativeZoom(handle, delta)
    }
  }

  fun resetCamera() {
    if (handle != 0L) {
      Office3DNative.nativeResetCamera(handle)
    }
  }

  fun hitTest(x: Float, y: Float, viewportW: Float, viewportH: Float): String? {
    if (handle == 0L) return null
    return Office3DNative.nativeHitTest(handle, x, y, viewportW, viewportH)
  }

  fun setHover(x: Float, y: Float, viewportW: Float, viewportH: Float): String? {
    if (handle == 0L) return null
    return Office3DNative.nativeSetHover(handle, x, y, viewportW, viewportH)
  }

  fun clearHover() {
    if (handle != 0L) {
      Office3DNative.nativeClearHover(handle)
    }
  }

  fun focusTarget(targetId: String) {
    if (handle != 0L) {
      Office3DNative.nativeFocusTarget(handle, targetId)
    }
  }

  fun latestLabelsPayload(): Map<String, Any>? {
    if (handle == 0L) return null
    val raw = Office3DNative.nativeLatestLabelsJson(handle) ?: return null
    return try {
      val obj = JSONObject(raw)
      mapOf(
        "width" to obj.optInt("width", width),
        "height" to obj.optInt("height", height),
        "labels" to obj.optString("labels", "[]"),
      )
    } catch (_: Exception) {
      null
    }
  }

  fun dispose() {
    if (!disposed.compareAndSet(false, true)) return
    producer.setCallback(null)
    detachCurrentSurface()
    val deadHandle = handle
    handle = 0L
    if (deadHandle != 0L) {
      Office3DNative.nativeDestroy(deadHandle)
    }
    producer.release()
  }
}

class Office3DTexturePlugin private constructor(
  private val registry: TextureRegistry,
  private val channel: MethodChannel,
) : MethodChannel.MethodCallHandler {
  private var session: OfficeTextureSession? = null

  companion object {
    fun register(flutterEngine: FlutterEngine): Office3DTexturePlugin {
      val channel = MethodChannel(
        flutterEngine.dartExecutor.binaryMessenger,
        "triage/office_3d_texture",
      )
      val plugin = Office3DTexturePlugin(flutterEngine.renderer, channel)
      channel.setMethodCallHandler(plugin)
      return plugin
    }
  }

  override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
    when (call.method) {
      "create" -> {
        session?.dispose()
        session = null
        val w = (call.argument<Number>("width")?.toInt() ?: 800).coerceAtLeast(64)
        val h = (call.argument<Number>("height")?.toInt() ?: 520).coerceAtLeast(64)
        val created = OfficeTextureSession.create(registry, channel, w, h)
        if (created == null) {
          result.success(mapOf("available" to false))
        } else {
          session = created
          result.success(mapOf("available" to true, "textureId" to created.textureId))
        }
      }

      "dispose" -> {
        session?.dispose()
        session = null
        result.success(null)
      }

      "setPaused" -> {
        session?.setPaused(call.argument<Boolean>("paused") ?: false)
        result.success(null)
      }

      "resize" -> {
        val w = call.argument<Number>("width")?.toInt() ?: 0
        val h = call.argument<Number>("height")?.toInt() ?: 0
        session?.resize(w, h)
        result.success(null)
      }

      "updateState" -> {
        val json = call.argument<String>("json")
        if (json != null) {
          session?.updateState(json)
        }
        result.success(null)
      }

      "orbit" -> {
        val dx = call.argument<Number>("dx")?.toFloat() ?: 0f
        val dy = call.argument<Number>("dy")?.toFloat() ?: 0f
        session?.orbit(dx, dy)
        result.success(null)
      }

      "zoom" -> {
        val delta = call.argument<Number>("delta")?.toFloat() ?: 0f
        session?.zoom(delta)
        result.success(null)
      }

      "resetCamera" -> {
        session?.resetCamera()
        result.success(null)
      }

      "hitTest" -> {
        val x = call.argument<Number>("x")?.toFloat() ?: 0f
        val y = call.argument<Number>("y")?.toFloat() ?: 0f
        val vw = call.argument<Number>("viewportW")?.toFloat() ?: 1f
        val vh = call.argument<Number>("viewportH")?.toFloat() ?: 1f
        result.success(session?.hitTest(x, y, vw, vh))
      }

      "setHover" -> {
        val x = call.argument<Number>("x")?.toFloat() ?: 0f
        val y = call.argument<Number>("y")?.toFloat() ?: 0f
        val vw = call.argument<Number>("viewportW")?.toFloat() ?: 1f
        val vh = call.argument<Number>("viewportH")?.toFloat() ?: 1f
        result.success(session?.setHover(x, y, vw, vh))
      }

      "clearHover" -> {
        session?.clearHover()
        result.success(null)
      }

      "focusTarget" -> {
        val targetId = call.argument<String>("targetId") ?: ""
        session?.focusTarget(targetId)
        result.success(null)
      }

      "latestLabels" -> {
        result.success(session?.latestLabelsPayload())
      }

      else -> result.notImplemented()
    }
  }

  fun dispose() {
    channel.setMethodCallHandler(null)
    session?.dispose()
    session = null
  }
}
