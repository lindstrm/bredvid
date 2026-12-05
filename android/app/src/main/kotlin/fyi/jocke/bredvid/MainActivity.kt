package fyi.jocke.bredvid

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.window.OnBackInvokedDispatcher
import org.json.JSONObject
import kotlin.math.min
import kotlin.math.roundToInt

class MainActivity : Activity(), SurfaceHolder.Callback, StreamClient.Listener {
    private lateinit var root: View
    private lateinit var form: View
    private lateinit var hostField: EditText
    private lateinit var status: TextView
    private lateinit var video: SurfaceView
    private lateinit var stats: TextView
    private lateinit var pcsLabel: TextView
    private lateinit var pcs: LinearLayout

    /** Where to stream to while the stream view is up; survives the surface being recreated. */
    private var target: Pair<String, Int>? = null
    private var client: StreamClient? = null
    /** The client being replaced while switching streams (Wi-Fi to USB). */
    private var switchingFrom: StreamClient? = null

    private var resumed = false
    /**
     * Until when (elapsedRealtime) a scan that finds exactly one PC connects by
     * itself. Set when the app comes to the front on the form and when a running
     * stream drops; cleared once anything connects or the user backs out of a stream.
     */
    private var autoConnectUntil = 0L
    /** When the current stream's first STREAM_START arrived (elapsedRealtime), 0 if not yet. */
    private var streamingSince = 0L
    @Volatile private var scanning = false
    private var scanner: Thread? = null
    private var shown: List<FoundPc> = emptyList()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }
        root = findViewById(R.id.root)
        form = findViewById(R.id.form)
        hostField = findViewById(R.id.host)
        status = findViewById(R.id.status)
        video = findViewById(R.id.video)
        stats = findViewById(R.id.stats)
        pcsLabel = findViewById(R.id.pcs_label)
        pcs = findViewById(R.id.pcs)

        hostField.setText(getPreferences(MODE_PRIVATE).getString("host", "127.0.0.1"))
        hostField.setOnEditorActionListener { _, _, _ -> connect(); true }
        findViewById<Button>(R.id.connect).setOnClickListener { connect() }
        video.holder.addCallback(this)
        video.setOnClickListener {
            stats.visibility = if (stats.visibility == View.VISIBLE) View.GONE else View.VISIBLE
        }
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
                if (target != null) disconnect(null) else finish()
            }
        }
        handleLaunch(intent)
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        if (target == null) {
            autoConnectUntil = SystemClock.elapsedRealtime() + AUTO_CONNECT_WINDOW_MS
            startScanning()
        }
    }

    override fun onPause() {
        super.onPause()
        resumed = false
        stopScanning()
    }

    /** Looks for PCs every couple of seconds while the form is showing. */
    private fun startScanning() {
        if (scanner != null || !resumed) return
        scanning = true
        scanner = Thread({
            while (scanning) {
                val found = try {
                    Discovery.scan()
                } catch (e: Exception) {
                    // Discovery must never take the app down; the IP field still works.
                    Log.w(TAG, "discovery failed", e)
                    emptyList()
                }
                runOnUiThread { showFound(found) }
                try {
                    Thread.sleep(SCAN_INTERVAL_MS)
                } catch (_: InterruptedException) {
                    break
                }
            }
        }, "bredvid-discovery").also { it.start() }
    }

    private fun stopScanning() {
        scanning = false
        scanner?.interrupt()
        scanner = null
    }

    private fun showFound(found: List<FoundPc>) {
        if (target != null || scanner == null) return
        val autoConnect = SystemClock.elapsedRealtime() < autoConnectUntil
        if (autoConnect) Log.i(TAG, "scan found ${found.size} PC(s) while auto-connecting")
        if (found.size == 1 && autoConnect) {
            connectTo(found[0].target)
            return
        }
        if (found == shown) return
        shown = found
        pcsLabel.setText(if (found.isEmpty()) R.string.pcs_searching else R.string.pcs_found)
        pcs.removeAllViews()
        for (pc in found) {
            pcs.addView(Button(this).apply {
                text = getString(R.string.pc_entry, pc.name, pc.address)
                isAllCaps = false
                setOnClickListener { connectTo(pc.target) }
            })
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleLaunch(intent)
    }

    /** The PC opens the app over USB with the address to use through the cable. */
    private fun handleLaunch(intent: Intent?) {
        val address = intent?.getStringExtra(EXTRA_HOST) ?: return
        intent.removeExtra(EXTRA_HOST)
        connectTo(address)
    }

    // Android 12 and older (the Tab S6) still deliver back here.
    @SuppressLint("GestureBackNavigation")
    @Deprecated("Only used before OnBackInvokedCallback takes over")
    override fun onBackPressed() {
        if (target != null) disconnect(null) else super.onBackPressed()
    }

    private fun connect() {
        val text = hostField.text.toString().trim()
        if (text.isEmpty()) return
        getPreferences(MODE_PRIVATE).edit().putString("host", text).apply()
        getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(hostField.windowToken, 0)
        connectTo(text)
    }

    /** Streams from `host[:port]`, switching over if already streaming from somewhere else. */
    private fun connectTo(address: String) {
        val host = address.substringBeforeLast(':', address)
        val port = address.substringAfterLast(':', "").toIntOrNull() ?: StreamClient.DEFAULT_PORT
        if (target == host to port && client != null) return
        Log.i(TAG, "connecting to $host:$port")
        stopScanning()
        autoConnectUntil = 0
        streamingSince = 0
        val old = client
        client = null
        target = host to port
        status.text = ""
        form.visibility = View.GONE
        hideSystemBars(true)
        if (old != null) {
            // Its decoder still owns the surface; start the new one once it has let go (onClosed).
            switchingFrom = old
            old.stop()
        } else if (video.visibility == View.VISIBLE && video.holder.surface.isValid) {
            startClient(video.holder)
        } else {
            video.visibility = View.VISIBLE // surfaceCreated starts the client
        }
    }

    private fun disconnect(error: String?) {
        if (error != null) Log.w(TAG, "disconnected: $error")
        target = null
        streamingSince = 0
        client?.stop()
        client = null
        video.visibility = View.GONE
        video.layoutParams = FrameLayout.LayoutParams(
            FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT,
        )
        stats.text = ""
        form.visibility = View.VISIBLE
        status.text = error ?: ""
        hideSystemBars(false)
        startScanning()
    }

    override fun surfaceCreated(holder: SurfaceHolder) = startClient(holder)

    private fun startClient(holder: SurfaceHolder) {
        val (host, port) = target ?: return
        val bounds = windowManager.maximumWindowMetrics.bounds
        val hello = JSONObject()
            .put("proto", StreamClient.PROTO_VERSION)
            .put("name", Build.MODEL)
            .put("width", bounds.width())
            .put("height", bounds.height())
            .put("fps", display?.refreshRate?.roundToInt() ?: 60)
        client = StreamClient(host, port, holder.surface, hello, this).also { it.start() }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        // App went to the background: stop, and reconnect when the surface comes back.
        client?.stop()
        client = null
    }

    override fun onStreamStart(client: StreamClient, width: Int, height: Int) = runOnUiThread {
        if (client === this.client) {
            streamingSince = SystemClock.elapsedRealtime()
            fitVideo(width, height)
        }
    }

    override fun onStats(client: StreamClient, text: String) = runOnUiThread {
        if (client === this.client) stats.text = text
    }

    override fun onClosed(client: StreamClient, error: String?) = runOnUiThread {
        if (client === switchingFrom) {
            switchingFrom = null
            if (target != null && this.client == null && video.holder.surface.isValid) startClient(video.holder)
        } else if (client === this.client) {
            // A stream that ran for a while and then dropped (USB pulled, PC restarted):
            // look for the PC again and reconnect, over Wi-Fi if the cable is gone.
            // A connection that fails straight away doesn't, so it can't loop.
            val now = SystemClock.elapsedRealtime()
            val wasStreaming = streamingSince > 0 && now - streamingSince > REARM_AFTER_MS
            Log.i(TAG, "stream closed (${if (streamingSince > 0) now - streamingSince else -1} ms in), reconnect: $wasStreaming")
            disconnect(error ?: "Disconnected")
            if (wasStreaming) autoConnectUntil = now + AUTO_CONNECT_WINDOW_MS
        }
    }

    /** Letterboxes the video if the PC display's aspect differs from the screen's. */
    private fun fitVideo(width: Int, height: Int) {
        val scale = min(root.width.toFloat() / width, root.height.toFloat() / height)
        video.layoutParams = FrameLayout.LayoutParams((width * scale).roundToInt(), (height * scale).roundToInt()).apply {
            gravity = android.view.Gravity.CENTER
        }
    }

    private fun hideSystemBars(hide: Boolean) {
        val controller = window.insetsController ?: return
        if (hide) {
            controller.hide(WindowInsets.Type.systemBars())
            controller.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        } else {
            controller.show(WindowInsets.Type.systemBars())
        }
    }

    companion object {
        /** Set by the PC's USB watcher (host/src/usb.rs) when it opens the app. */
        const val EXTRA_HOST = "fyi.jocke.bredvid.HOST"
        private const val SCAN_INTERVAL_MS = 2000L
        /** A few scans' worth, so one lost reply right at launch doesn't cost the auto-connect. */
        private const val AUTO_CONNECT_WINDOW_MS = 8000L
        /** How long a stream must have run before a drop triggers reconnecting. */
        private const val REARM_AFTER_MS = 5000L
        private const val TAG = "Bredvid"
    }
}
