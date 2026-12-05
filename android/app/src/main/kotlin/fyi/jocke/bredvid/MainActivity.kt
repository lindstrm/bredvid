package fyi.jocke.bredvid

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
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

    /** Where to stream to while the stream view is up; survives the surface being recreated. */
    private var target: Pair<String, Int>? = null
    private var client: StreamClient? = null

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
        client?.stop()
        client = null
        target = host to port
        status.text = ""
        form.visibility = View.GONE
        hideSystemBars(true)
        if (video.visibility == View.VISIBLE && video.holder.surface.isValid) {
            startClient(video.holder)
        } else {
            video.visibility = View.VISIBLE // surfaceCreated starts the client
        }
    }

    private fun disconnect(error: String?) {
        target = null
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
        if (client === this.client) fitVideo(width, height)
    }

    override fun onStats(client: StreamClient, text: String) = runOnUiThread {
        if (client === this.client) stats.text = text
    }

    override fun onClosed(client: StreamClient, error: String?) = runOnUiThread {
        if (client === this.client) disconnect(error ?: "Disconnected")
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
    }
}
