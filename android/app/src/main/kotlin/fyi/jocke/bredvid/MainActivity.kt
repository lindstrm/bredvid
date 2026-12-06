package fyi.jocke.bredvid

import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import android.text.InputFilter
import android.text.InputType
import android.util.Log
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.window.OnBackInvokedDispatcher
import org.json.JSONObject
import java.util.UUID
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
     * Volatile: the discovery thread reads it to decide whether to probe USB.
     */
    @Volatile private var autoConnectUntil = 0L
    /** When the current stream's first STREAM_START arrived (elapsedRealtime), 0 if not yet. */
    private var streamingSince = 0L
    @Volatile private var scanning = false
    private var scanner: Thread? = null
    /** The PC list as last drawn: each PC and whether this device is paired with it. */
    private var shown: List<Pair<FoundPc, Boolean>> = emptyList()

    /** The code typed into the pair dialog, sent with the next connection only. */
    private var pairCode: String? = null
    /** Up while asking for a PC's pairing code; scanning and auto-connect wait meanwhile. */
    private var pairDialog: AlertDialog? = null

    private val prefs by lazy { getPreferences(MODE_PRIVATE) }
    /** Random per-install ID sent in every HELLO; PCs keep their pairing under it. */
    private val deviceId: String by lazy {
        prefs.getString(KEY_DEVICE_ID, null)
            ?: UUID.randomUUID().toString().also { prefs.edit().putString(KEY_DEVICE_ID, it).apply() }
    }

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
        if (target == null && pairDialog == null) {
            autoConnectUntil = SystemClock.elapsedRealtime() + AUTO_CONNECT_WINDOW_MS
            startScanning()
        }
    }

    override fun onPause() {
        super.onPause()
        resumed = false
        stopScanning()
    }

    override fun onDestroy() {
        pairDialog?.dismiss()
        pairDialog = null
        super.onDestroy()
    }

    /** Looks for PCs every couple of seconds while the form is showing. */
    private fun startScanning() {
        if (scanner != null || !resumed || pairDialog != null) return
        scanning = true
        scanner = Thread({
            while (scanning) {
                // The cable first: a PC over USB beats the same PC over Wi-Fi, and
                // pairs by itself. Only while connecting by itself, since each probe
                // shows up in the PC's log as a short visit.
                val autoConnecting = SystemClock.elapsedRealtime() < autoConnectUntil
                var usb: FoundPc? = null
                val found = try {
                    usb = if (autoConnecting) Discovery.probeUsb() else null
                    if (usb != null) emptyList() else Discovery.scan()
                } catch (e: Exception) {
                    // Discovery must never take the app down; the IP field still works.
                    Log.w(TAG, "discovery failed", e)
                    emptyList()
                }
                runOnUiThread { showFound(found, usb) }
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

    private fun showFound(found: List<FoundPc>, usb: FoundPc? = null) {
        if (target != null || scanner == null) return
        val autoConnect = SystemClock.elapsedRealtime() < autoConnectUntil
        if (usb != null && autoConnect) {
            Log.i(TAG, "found ${usb.name} over USB while auto-connecting")
            connectTo(usb.target)
            return
        }
        if (autoConnect) Log.i(TAG, "scan found ${found.size} PC(s) while auto-connecting")
        if (found.size == 1 && autoConnect) {
            connectTo(found[0].target)
            return
        }
        val rows = found.map { it to (it.id.isNotEmpty() && prefs.contains(secretKey(it.id))) }
        if (rows == shown) return
        shown = rows
        pcsLabel.setText(if (found.isEmpty()) R.string.pcs_searching else R.string.pcs_found)
        pcs.removeAllViews()
        for ((pc, paired) in rows) {
            pcs.addView(Button(this).apply {
                text = getString(if (paired) R.string.pc_entry_paired else R.string.pc_entry, pc.name, pc.address)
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
        connectTo(host, port, null)
    }

    /** [code]: a pairing code from the pair dialog, sent with this connection. */
    private fun connectTo(host: String, port: Int, code: String?) {
        if (target == host to port && client != null) return
        Log.i(TAG, "connecting to $host:$port" + if (code != null) " with a pairing code" else "")
        pairDialog?.let {
            pairDialog = null
            it.dismiss()
        }
        stopScanning()
        autoConnectUntil = 0
        streamingSince = 0
        pairCode = code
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

    /** Back to the form; [scan] false while the pair dialog takes over. */
    private fun disconnect(error: String?, scan: Boolean = true) {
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
        if (scan) startScanning()
    }

    override fun surfaceCreated(holder: SurfaceHolder) = startClient(holder)

    private fun startClient(holder: SurfaceHolder) {
        val (host, port) = target ?: return
        val bounds = windowManager.maximumWindowMetrics.bounds
        val hello = JSONObject()
            .put("proto", StreamClient.PROTO_VERSION)
            .put("name", deviceName())
            .put("width", bounds.width())
            .put("height", bounds.height())
            .put("fps", display?.refreshRate?.roundToInt() ?: 60)
        val code = pairCode
        pairCode = null
        client = StreamClient(host, port, holder.surface, hello, deviceId, code, this).also { it.start() }
    }

    /** The name the user knows this device by ("Galaxy Tab S6"), else the model ("SM-T860"). */
    private fun deviceName(): String =
        Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)
            ?.trim()?.takeIf { it.isNotEmpty() } ?: Build.MODEL

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        // App went to the background: stop, and reconnect when the surface comes back.
        client?.stop()
        client = null
    }

    override fun secretFor(hostId: String): ByteArray? =
        prefs.getString(secretKey(hostId), null)?.let { Pairing.unhex(it) }

    override fun onPaired(client: StreamClient, hostId: String, secret: ByteArray) {
        // Replaces any older secret for this PC; only PAIRED ever changes a stored secret.
        prefs.edit().putString(secretKey(hostId), Pairing.hex(secret)).apply()
        Log.i(TAG, "paired with PC $hostId")
    }

    override fun onPairRequired(client: StreamClient, hostName: String, reason: String) = runOnUiThread {
        if (client !== this.client || isFinishing || isDestroyed) return@runOnUiThread
        val (host, port) = target ?: return@runOnUiThread
        Log.i(TAG, "$hostName wants its pairing code ($reason)")
        // Not a dropped stream: no error text and no reconnect window. The client
        // ends by itself; its onClosed is ignored once it's no longer this.client.
        this.client = null
        disconnect(null, scan = false)
        autoConnectUntil = 0
        showPairDialog(host, port, hostName, reason)
    }

    override fun onHostClosed(client: StreamClient, reason: String) = runOnUiThread {
        if (client !== this.client || isFinishing || isDestroyed) return@runOnUiThread
        Log.i(TAG, "the PC closed the stream ($reason)")
        // Like Back: the PC meant it, so no reconnect window. The client ends by
        // itself; its onClosed is ignored once it's no longer this.client.
        this.client = null
        disconnect(getString(R.string.closed_by_pc))
        autoConnectUntil = 0
    }

    /** Asks for the code the PC shows. OK reconnects with it; Cancel stays on the form. */
    private fun showPairDialog(host: String, port: Int, hostName: String, reason: String) {
        stopScanning()
        val field = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_NUMBER
            filters = arrayOf(InputFilter.LengthFilter(6))
            hint = getString(R.string.pair_code_hint)
            imeOptions = EditorInfo.IME_ACTION_DONE
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
        }
        val pad = (24 * resources.displayMetrics.density).roundToInt()
        val box = FrameLayout(this).apply {
            setPadding(pad, 0, pad, 0)
            addView(field)
        }
        val why = when (reason) {
            "wrong_code" -> R.string.pair_wrong_code
            "expired" -> R.string.pair_expired
            "busy" -> R.string.pair_busy
            "locked" -> R.string.pair_locked
            else -> null
        }
        val message = getString(R.string.pair_message) + (why?.let { "\n\n" + getString(it) } ?: "")
        val dialog = AlertDialog.Builder(this)
            .setTitle(getString(R.string.pair_title, hostName))
            .setMessage(message)
            .setView(box)
            .setPositiveButton(android.R.string.ok) { _, _ ->
                pairDialog = null
                connectTo(host, port, field.text.toString().trim().ifEmpty { null })
            }
            .setNegativeButton(android.R.string.cancel) { _, _ -> cancelPairing() }
            .setOnCancelListener { cancelPairing() }
            .create()
        field.setOnEditorActionListener { _, _, _ ->
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
            true
        }
        dialog.window?.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE)
        pairDialog = dialog
        dialog.show()
        field.requestFocus()
    }

    /** Back on the form without connecting by itself; the PC list still works. */
    private fun cancelPairing() {
        pairDialog = null
        autoConnectUntil = 0
        startScanning()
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
        private const val KEY_DEVICE_ID = "device_id"

        /** Preference key for the secret a PC gave this device, by its host ID. */
        private fun secretKey(hostId: String) = "secret.$hostId"
    }
}
