package com.ninjakatt.bredvid

import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.graphics.text.LineBreaker
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import android.util.TypedValue
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.animation.AccelerateDecelerateInterpolator
import android.view.animation.AlphaAnimation
import android.view.animation.Animation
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

/**
 * The whole app. Which view is up follows from the state below ([target],
 * [picture], [pairing], [notice], [found]); [show] asks [Screens.pick] which
 * view that is and draws it. Every view before the picture sits in
 * the outline, over the video; once the picture is up only the video is left.
 */
class MainActivity : Activity(), SurfaceHolder.Callback, StreamClient.Listener {
    private lateinit var root: View
    private lateinit var video: SurfaceView

    // The overlay after a tap on the picture.
    private lateinit var hud: View
    private lateinit var hudName: TextView
    private lateinit var hudLink: TextView
    private lateinit var stats: TextView

    // Everything before the picture: the outline, the sentence on the left, rows or keys on the right.
    private lateinit var cover: View
    private lateinit var screen: View
    private lateinit var meKind: TextView
    private lateinit var meName: TextView
    private lateinit var meSize: TextView
    private lateinit var sentenceRow: View
    private lateinit var dot: View
    private lateinit var sentence: TextView
    private lateinit var codeRow: LinearLayout
    private lateinit var line: TextView
    private lateinit var cancel: Button
    private lateinit var side: View
    private lateinit var rowsLabel: View
    private lateinit var rows: LinearLayout
    private lateinit var addr: View
    private lateinit var hostField: EditText
    private lateinit var pad: LinearLayout
    private val places = ArrayList<TextView>()
    private val digitKeys = ArrayList<Button>()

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
    /** What the last scan found. */
    private var found: List<FoundPc> = emptyList()

    /** The code typed on the code view's keys, sent with the next connection only. */
    private var pairCode: String? = null
    /** Set while a PC's pairing code is being asked for; scanning and auto-connect wait meanwhile. */
    private var pairing: PairRequest? = null

    /** The PC of the current or the last connection; its name once known. Views name it. */
    private var peer: Peer? = null
    /** The current client has delivered STREAM_START: the picture is up, with nothing over it. */
    private var picture = false
    /** The size of the picture the PC sends, from its STREAM_START. */
    private var streamSize: Pair<Int, Int>? = null
    /** Why the list shows a sentence of its own (dropped, ended on the PC, an error). */
    private var notice: Notice? = null
    /** The rows as last drawn, so a scan that changes nothing redraws nothing. */
    private var rowsShown: List<Row>? = null
    /** The last "showing ..." line written to the log. */
    private var showing = ""

    private val prefs by lazy { getPreferences(MODE_PRIVATE) }
    /** Random per-install ID sent in every HELLO; PCs keep their pairing under it. */
    private val deviceId: String by lazy {
        prefs.getString(KEY_DEVICE_ID, null)
            ?: UUID.randomUUID().toString().also { prefs.edit().putString(KEY_DEVICE_ID, it).apply() }
    }

    private data class Peer(val name: String?, val host: String, val port: Int)

    /** A PC's request for its code, and the digits typed so far. */
    private class PairRequest(val host: String, val port: Int, val hostName: String, val reason: String) {
        val entry = CodeEntry(locked = Screens.pairWhy(reason) == PairWhy.LOCKED)
    }

    /** What this device tells the PC about itself in HELLO (the screen in pixels and millimetres). */
    private data class Self(
        val name: String,
        val width: Int,
        val height: Int,
        val fps: Int,
        val widthMm: Int,
        val heightMm: Int,
    )

    private sealed class Row {
        data class Pc(val pc: FoundPc, val paired: Boolean) : Row()
        data class Fact(val key: String, val value: String) : Row()
    }

    /** What one view is made of. */
    private class Parts(
        val sentence: String,
        val outline: Int = R.drawable.outline_dashed,
        /** The square before the sentence (a drawable), 0 for none. */
        val dot: Int = 0,
        val line: String? = null,
        /** The right-hand column; null for the code's keys. */
        val rows: List<Row>?,
        /** The rows are the PCs (or the hints when there are none), with the address field under them. */
        val list: Boolean = false,
        val cancel: Boolean = false,
    )

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }
        root = findViewById(R.id.root)
        video = findViewById(R.id.video)
        hud = findViewById(R.id.hud)
        hudName = findViewById(R.id.hud_name)
        hudLink = findViewById(R.id.hud_link)
        stats = findViewById(R.id.stats)
        cover = findViewById(R.id.cover)
        screen = findViewById(R.id.screen)
        meKind = findViewById(R.id.me_kind)
        meName = findViewById(R.id.me_name)
        meSize = findViewById(R.id.me_size)
        sentenceRow = findViewById(R.id.sentence_row)
        dot = findViewById(R.id.dot)
        sentence = findViewById(R.id.sentence)
        codeRow = findViewById(R.id.code)
        line = findViewById(R.id.line)
        cancel = findViewById(R.id.cancel)
        side = findViewById(R.id.side)
        rowsLabel = findViewById(R.id.rows_label)
        rows = findViewById(R.id.rows)
        addr = findViewById(R.id.addr)
        hostField = findViewById(R.id.host)
        pad = findViewById(R.id.pad)
        buildCodeViews()

        // A tap beside a button ends here, not on the video underneath (which toggles the overlay).
        cover.isClickable = true
        hud.isClickable = true
        // Where the app is drawn under the system bars, a cutout or the keyboard
        // (Android 15 and later), keep the outline clear of them.
        cover.setOnApplyWindowInsetsListener { v, insets ->
            val i = insets.getInsets(
                WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime(),
            )
            v.setPadding(i.left, i.top, i.right, i.bottom)
            insets
        }

        hostField.setOnEditorActionListener { _, _, _ -> connect(); true }
        findViewById<Button>(R.id.connect).setOnClickListener { connect() }
        cancel.setOnClickListener { back() }
        findViewById<Button>(R.id.hud_disconnect).setOnClickListener { back() }
        video.holder.addCallback(this)
        video.setOnClickListener { toggleHud() }
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
                if (!back()) finish()
            }
        }
        showSelf()
        show()
        handleLaunch(intent)
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        if (target == null && pairing == null) {
            autoConnectUntil = SystemClock.elapsedRealtime() + AUTO_CONNECT_WINDOW_MS
            startScanning()
        }
        showSelf()
        show()
    }

    override fun onPause() {
        super.onPause()
        resumed = false
        stopScanning()
        dot.clearAnimation()
    }

    /** Looks for PCs every couple of seconds while a list view is showing. */
    private fun startScanning() {
        if (scanner != null || !resumed || pairing != null) return
        scanning = true
        scanner = Thread({
            while (scanning) {
                // The cable first: a PC over USB beats the same PC over Wi-Fi, and
                // pairs by itself. While connecting by itself it's taken straight
                // away; otherwise it heads the list, so USB can be picked by hand.
                // The PC doesn't log these probes (they hang up before HELLO).
                val autoConnecting = SystemClock.elapsedRealtime() < autoConnectUntil
                var usb: FoundPc? = null
                val found = try {
                    usb = Discovery.probeUsb()
                    if (usb != null && autoConnecting) emptyList() else Discovery.scan()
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
            connectTo(usb.target, usb.name)
            return
        }
        if (autoConnect) Log.i(TAG, "scan found ${found.size} PC(s) while auto-connecting")
        if (found.size == 1 && autoConnect) {
            connectTo(found[0].target, found[0].name)
            return
        }
        this.found = listOfNotNull(usb) + found
        show()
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
        if (!back()) super.onBackPressed()
    }

    /**
     * Back, and the Cancel and Disconnect buttons: out of a stream (or a
     * connection being made) or out of the code view, to the PC list with no
     * message. False when the list is already showing.
     */
    private fun back(): Boolean {
        when {
            target != null -> disconnect(null)
            pairing != null -> cancelPairing()
            else -> return false
        }
        return true
    }

    /** Digits and Backspace from a hardware keyboard type the code, like the keys on the screen. */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (pairing != null && event.action == KeyEvent.ACTION_DOWN) {
            val digit = digitOf(event)
            if (digit != null) {
                typeDigit(digit)
                return true
            }
            if (event.keyCode == KeyEvent.KEYCODE_DEL) {
                deleteDigit()
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    /** The digit a key press types, whatever the keyboard's layout; the number block counts with NumLock on. */
    private fun digitOf(event: KeyEvent): Char? {
        val typed = event.unicodeChar.toChar()
        if (typed in '0'..'9') return typed
        val code = event.keyCode
        if (code in KeyEvent.KEYCODE_NUMPAD_0..KeyEvent.KEYCODE_NUMPAD_9 && event.isNumLockOn) {
            return '0' + (code - KeyEvent.KEYCODE_NUMPAD_0)
        }
        return null
    }

    /** Connect beside the address field. */
    private fun connect() {
        val text = hostField.text.toString().trim()
        if (text.isEmpty()) return
        connectTo(text)
    }

    /**
     * Streams from `host[:port]`, switching over if already streaming from somewhere else.
     * [name]: the PC's name when the caller knows it (a PC from the list).
     */
    private fun connectTo(address: String, name: String? = null) {
        val host = address.substringBeforeLast(':', address)
        val port = address.substringAfterLast(':', "").toIntOrNull() ?: StreamClient.DEFAULT_PORT
        connectTo(host, port, null, name)
    }

    /** [code]: a pairing code from the code view, sent with this connection. */
    private fun connectTo(host: String, port: Int, code: String?, name: String?) {
        if (target == host to port && client != null) return
        Log.i(TAG, "connecting to $host:$port" + if (code != null) " with a pairing code" else "")
        pairing = null
        stopScanning()
        autoConnectUntil = 0
        streamingSince = 0
        pairCode = code
        val old = client
        client = null
        target = host to port
        peer = Peer(name, host, port)
        picture = false
        notice = null
        hideSystemBars(true)
        show()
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

    /**
     * Back to the list. [error] is only logged; [notice] is what the list says
     * about it. [scan] false while the code view takes over.
     */
    private fun disconnect(error: String?, scan: Boolean = true, notice: Notice? = null) {
        if (error != null) Log.w(TAG, "disconnected: $error")
        target = null
        streamingSince = 0
        picture = false
        this.notice = notice
        client?.stop()
        client = null
        video.visibility = View.GONE
        video.layoutParams = FrameLayout.LayoutParams(
            FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT,
        )
        stats.text = ""
        hideSystemBars(false)
        show()
        if (scan) startScanning()
    }

    override fun surfaceCreated(holder: SurfaceHolder) = startClient(holder)

    private fun startClient(holder: SurfaceHolder) {
        val (host, port) = target ?: return
        val me = self()
        val hello = JSONObject()
            .put("proto", StreamClient.PROTO_VERSION)
            .put("name", me.name)
            .put("width", me.width)
            .put("height", me.height)
            .put("fps", me.fps)
            .put("width_mm", me.widthMm)
            .put("height_mm", me.heightMm)
        val code = pairCode
        pairCode = null
        picture = false
        client = StreamClient(host, port, holder.surface, hello, deviceId, code, this).also { it.start() }
    }

    /** The name, size and refresh rate sent in HELLO; the views show the same values. */
    private fun self(): Self {
        val bounds = windowManager.maximumWindowMetrics.bounds
        val rate = try {
            display?.refreshRate
        } catch (_: UnsupportedOperationException) {
            null // a context without a display; an activity has one
        }
        // The PC draws the device to scale beside its monitors with these.
        val dm = resources.displayMetrics
        val (w, h) = bounds.width() to bounds.height()
        return Self(deviceName(), w, h, rate?.roundToInt() ?: 60, mm(w, dm.xdpi), mm(h, dm.ydpi))
    }

    private fun mm(px: Int, dpi: Float): Int = if (dpi > 0f) (px * 25.4f / dpi).roundToInt() else 0

    /** The name the user knows this device by ("Galaxy Tab S6"), else the model ("SM-T860"). */
    private fun deviceName(): String =
        Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)
            ?.trim()?.takeIf { it.isNotEmpty() } ?: Build.MODEL

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        // App went to the background: stop, and reconnect when the surface comes back.
        client?.stop()
        client = null
        if (target != null && !isDestroyed) {
            // Coming back starts a new connection, so it comes back to "Connecting".
            picture = false
            show()
        }
    }

    override fun secretFor(hostId: String): ByteArray? =
        prefs.getString(secretKey(hostId), null)?.let { Pairing.unhex(it) }

    override fun onHostName(client: StreamClient, hostName: String) = runOnUiThread {
        if (client !== this.client) return@runOnUiThread
        peer = peer?.copy(name = hostName)
        show()
    }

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
        // The code view: scanning stays off until the code is sent or cancelled.
        stopScanning()
        pairing = PairRequest(host, port, hostName, reason)
        disconnect(null, scan = false)
        autoConnectUntil = 0
    }

    override fun onHostClosed(client: StreamClient, reason: String) = runOnUiThread {
        if (client !== this.client || isFinishing || isDestroyed) return@runOnUiThread
        Log.i(TAG, "the PC closed the stream ($reason)")
        // Like Back: the PC meant it, so no reconnect window. The client ends by
        // itself; its onClosed is ignored once it's no longer this.client.
        this.client = null
        disconnect(getString(R.string.closed_by_pc), notice = Notice.Closed(reason))
        autoConnectUntil = 0
    }

    /** A digit from the code view's keys or a keyboard. The sixth one sends the code: there is no OK. */
    private fun typeDigit(digit: Char) {
        val request = pairing ?: return
        val code = request.entry.digit(digit)
        showCode(request.entry)
        if (code != null) {
            Log.i(TAG, "sending the code typed on the keys")
            connectTo(request.host, request.port, code, request.hostName)
        }
    }

    private fun deleteDigit() {
        val request = pairing ?: return
        request.entry.delete()
        showCode(request.entry)
    }

    /** Back on the list without connecting by itself; the PC list still works. */
    private fun cancelPairing() {
        pairing = null
        autoConnectUntil = 0
        startScanning()
        show()
    }

    override fun onStreamStart(client: StreamClient, width: Int, height: Int) = runOnUiThread {
        if (client === this.client) {
            streamingSince = SystemClock.elapsedRealtime()
            fitVideo(width, height)
            picture = true
            streamSize = width to height
            fillHud()
            show()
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
            val text = error ?: getString(R.string.disconnected)
            if (wasStreaming) {
                // Set before the scanner starts, which reads it on its own thread.
                autoConnectUntil = now + AUTO_CONNECT_WINDOW_MS
                // The list from before the stream is old news; "looking again" starts empty.
                // Each scan redraws, so the list is back within a scan of the window ending.
                found = emptyList()
                disconnect(text, notice = Notice.Dropped(text, autoConnectUntil))
            } else {
                disconnect(text, notice = Notice.Failed(text))
            }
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

    // ---- drawing ----

    /** Draws what the state says: the picture with nothing over it, or one of the views in the outline. */
    private fun show() {
        val request = pairing
        val which = Screens.pick(
            Situation(
                connecting = target != null,
                picture = picture,
                pairing = request != null,
                notice = notice,
                pcs = found.size,
                now = SystemClock.elapsedRealtime(),
            ),
        )
        logShowing(which)
        val error = Screens.asSentence(
            when (val n = notice) {
                is Notice.Dropped -> n.error
                is Notice.Failed -> n.error
                else -> ""
            },
        )
        val parts = when (which) {
            Screen.STREAMING -> {
                blink(false)
                cover.visibility = View.GONE
                return
            }
            Screen.SEARCHING -> Parts(
                getString(R.string.say_looking),
                dot = R.drawable.dot_wait,
                line = getString(R.string.line_looking),
                rows = listRows(),
                list = true,
            )
            Screen.FOUND -> Parts(
                if (found.size == 1) getString(R.string.say_one_pc) else getString(R.string.say_pcs, found.size.toString()),
                dot = R.drawable.dot_wait,
                line = getString(R.string.line_pick, kind()),
                rows = listRows(),
                list = true,
            )
            Screen.CONNECTING -> Parts(
                getString(R.string.say_connecting, Screens.unbroken(peerName())),
                outline = R.drawable.outline_solid,
                dot = R.drawable.dot_wait,
                rows = connectingFacts(),
                cancel = true,
            )
            Screen.PAIR -> {
                val why = Screens.pairWhy(request?.reason)?.let {
                    getString(
                        when (it) {
                            PairWhy.WRONG_CODE -> R.string.pair_wrong_code
                            PairWhy.EXPIRED -> R.string.pair_expired
                            PairWhy.BUSY -> R.string.pair_busy
                            PairWhy.LOCKED -> R.string.pair_locked
                        },
                    )
                }
                Parts(
                    getString(R.string.say_code, Screens.unbroken(request?.hostName ?: peerName())),
                    // Amber whenever the PC gave a reason the app has words for.
                    outline = if (why != null) R.drawable.outline_warn else R.drawable.outline_dashed,
                    line = why,
                    rows = null,
                    cancel = true,
                )
            }
            Screen.DROPPED -> Parts(
                error,
                outline = R.drawable.outline_warn,
                dot = R.drawable.dot_warn,
                line = getString(R.string.line_looking_again, peerName()),
                rows = droppedFacts(),
            )
            Screen.DROPPED_LIST -> Parts(
                error,
                outline = R.drawable.outline_warn,
                dot = R.drawable.dot_warn,
                rows = listRows(),
                list = true,
            )
            Screen.CLOSED -> Parts(
                getString(R.string.closed_by_pc),
                dot = R.drawable.dot_wait,
                line = getString(R.string.line_closed, peerName(), kind()),
                rows = listRows(),
                list = true,
            )
            Screen.ERROR -> Parts(error, outline = R.drawable.outline_warn, rows = listRows(), list = true)
        }
        hud.visibility = View.GONE
        cover.visibility = View.VISIBLE
        screen.setBackgroundResource(parts.outline)

        // An error can be two sentences long: it gets the smaller size, never fewer words.
        val long = parts.sentence == error && Screens.isLong(error)
        sentence.setTextSize(TypedValue.COMPLEX_UNIT_PX, resources.getDimension(if (long) R.dimen.h1_long else R.dimen.h1))
        sentence.lineHeight = resources.getDimensionPixelSize(if (long) R.dimen.h1_long_line else R.dimen.h1_line)
        sentence.breakStrategy = if (long) LineBreaker.BREAK_STRATEGY_HIGH_QUALITY else LineBreaker.BREAK_STRATEGY_BALANCED
        if (sentence.text.toString() != parts.sentence) sentence.text = parts.sentence
        trimSentence()
        placeDot(parts.dot)
        blink(which == Screen.CONNECTING)

        line.visibility = if (parts.line != null) View.VISIBLE else View.GONE
        line.text = parts.line ?: ""
        line.setTextColor(getColor(if (which == Screen.PAIR) R.color.warn else R.color.muted))
        cancel.visibility = if (parts.cancel) View.VISIBLE else View.GONE

        val model = parts.rows
        codeRow.visibility = if (model == null) View.VISIBLE else View.GONE
        pad.visibility = if (model == null) View.VISIBLE else View.GONE
        side.visibility = if (model == null) View.GONE else View.VISIBLE
        if (model == null) {
            request?.let { showCode(it.entry) }
        } else {
            rowsLabel.visibility = if (parts.list && found.isNotEmpty()) View.VISIBLE else View.GONE
            showRows(model)
        }
        addr.visibility = if (parts.list) View.VISIBLE else View.GONE
        // The system keyboard belongs to the address field only: never on the code view.
        if (!parts.list) hideKeyboard()
    }

    /** The PCs that answered, or how to get one to answer. */
    private fun listRows(): List<Row> =
        if (found.isEmpty()) {
            listOf(
                Row.Fact(getString(R.string.hint_cable), getString(R.string.hint_cable_do)),
                Row.Fact(getString(R.string.hint_wifi), getString(R.string.hint_wifi_do)),
            )
        } else {
            // Over the cable the PC trusts the loopback peer and pairs without a code.
            found.map {
                Row.Pc(it, Screens.isLoopback(it.address) || (it.id.isNotEmpty() && prefs.contains(secretKey(it.id))))
            }
        }

    private fun connectingFacts(): List<Row> {
        val me = self()
        val p = peer
        val address = if (p != null) Screens.address(p.host, p.port) else ""
        val name = p?.name
        return listOf(
            Row.Fact(
                getString(R.string.fact_pc),
                if (name != null && name != address) getString(R.string.joined, name, address) else address,
            ),
            Row.Fact(getString(R.string.fact_link), linkText(long = true)),
            Row.Fact(
                getString(R.string.fact_asking),
                getString(R.string.asking_for, sizeText(me.width, me.height), me.fps.toString()),
            ),
        )
    }

    private fun droppedFacts(): List<Row> = listOf(
        Row.Fact(getString(R.string.fact_pc), peerName()),
        Row.Fact(getString(R.string.fact_was_on), linkText(long = true)),
        Row.Fact(getString(R.string.fact_trying), getString(R.string.trying, (AUTO_CONNECT_WINDOW_MS / 1000).toString())),
    )

    private fun showRows(model: List<Row>) {
        if (model == rowsShown) return
        rowsShown = model
        rows.removeAllViews()
        for (row in model) {
            when (row) {
                is Row.Pc -> {
                    val view = layoutInflater.inflate(R.layout.row_pc, rows, false)
                    view.findViewById<TextView>(R.id.pc_name).text = row.pc.name
                    view.findViewById<TextView>(R.id.pc_address).text =
                        if (Screens.isLoopback(row.pc.address)) getString(R.string.link_usb_cable)
                        else Screens.address(row.pc.address, row.pc.port)
                    view.findViewById<TextView>(R.id.pc_state)
                        .setText(if (row.paired) R.string.pc_paired else R.string.pc_unpaired)
                    view.setOnClickListener { connectTo(row.pc.target, row.pc.name) }
                    rows.addView(view)
                }
                is Row.Fact -> {
                    val view = layoutInflater.inflate(R.layout.row_fact, rows, false)
                    view.findViewById<TextView>(R.id.fact_key).text = row.key
                    view.findViewById<TextView>(R.id.fact_value).text = row.value
                    rows.addView(view)
                }
            }
        }
    }

    /** The six places, the next one marked; the digit keys greyed out while the PC refuses every code. */
    private fun showCode(entry: CodeEntry) {
        for ((i, place) in places.withIndex()) {
            place.text = entry.digits.getOrNull(i)?.toString() ?: ""
            place.isActivated = i == entry.next
        }
        for (key in digitKeys) {
            key.isEnabled = !entry.locked
            key.alpha = if (entry.locked) 0.35f else 1f
        }
    }

    /** The code's six places (grouped 3 + 3) and the twelve keys, made once. */
    private fun buildCodeViews() {
        val gap = resources.getDimensionPixelSize(R.dimen.place_gap)
        val groupGap = resources.getDimensionPixelSize(R.dimen.place_group_gap)
        for (i in 0 until CodeEntry.LENGTH) {
            val place = layoutInflater.inflate(R.layout.place, codeRow, false) as TextView
            (place.layoutParams as LinearLayout.LayoutParams).marginStart = when (i) {
                0 -> 0
                CodeEntry.LENGTH / 2 -> gap + groupGap
                else -> gap
            }
            codeRow.addView(place)
            places += place
        }
        val keyGap = resources.getDimensionPixelSize(R.dimen.key_gap)
        for ((r, keys) in listOf("123", "456", "789", " 0<").withIndex()) {
            val row = LinearLayout(this)
            // Not by their text's baseline: Delete is set smaller than the digits.
            row.isBaselineAligned = false
            for ((c, k) in keys.withIndex()) {
                val key = layoutInflater.inflate(if (k == '<') R.layout.key_quiet else R.layout.key, row, false) as Button
                (key.layoutParams as LinearLayout.LayoutParams).marginStart = if (c == 0) 0 else keyGap
                when (k) {
                    ' ' -> key.visibility = View.INVISIBLE
                    '<' -> {
                        key.setText(R.string.key_delete)
                        key.setOnClickListener { deleteDigit() }
                    }
                    else -> {
                        key.text = k.toString()
                        key.setOnClickListener { typeDigit(k) }
                        digitKeys += key
                    }
                }
                row.addView(key)
            }
            pad.addView(
                row,
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    topMargin = if (r == 0) 0 else keyGap
                },
            )
        }
    }

    /**
     * The sentence's lines are set closer than the font's own height, as on the
     * mock. Android only does that between lines, so the room the font keeps
     * above the first line and below the last is taken off here.
     */
    private fun trimSentence() {
        val metrics = sentence.paint.fontMetrics
        val spare = ((metrics.descent - metrics.ascent - sentence.lineHeight) / 2).roundToInt().coerceAtLeast(0)
        val params = sentenceRow.layoutParams as LinearLayout.LayoutParams
        if (params.topMargin != -spare || params.bottomMargin != -spare) {
            params.topMargin = -spare
            params.bottomMargin = -spare
            sentenceRow.layoutParams = params
        }
    }

    /** The square before the sentence: 0.3 em, sitting 0.14 em above the first line's baseline, as on the mock. */
    private fun placeDot(drawable: Int) {
        if (drawable == 0) {
            dot.visibility = View.GONE
            return
        }
        val em = sentence.textSize
        val size = (0.3f * em).roundToInt()
        dot.layoutParams = LinearLayout.LayoutParams(size, size).apply {
            topMargin = (-sentence.paint.fontMetrics.ascent - 0.44f * em).roundToInt().coerceAtLeast(0)
            marginEnd = (0.38f * em).roundToInt()
        }
        dot.setBackgroundResource(drawable)
        dot.visibility = View.VISIBLE
    }

    /** The square fades in and out while connecting, unless the user has turned animations off. */
    private fun blink(on: Boolean) {
        if (!on) {
            dot.clearAnimation()
        } else if (dot.animation == null && ValueAnimator.areAnimatorsEnabled()) {
            dot.startAnimation(
                AlphaAnimation(1f, 0.25f).apply {
                    duration = 600
                    interpolator = AccelerateDecelerateInterpolator()
                    repeatMode = Animation.REVERSE
                    repeatCount = Animation.INFINITE
                },
            )
        }
    }

    /** The corner of every view: what this device tells the PC about itself. */
    private fun showSelf() {
        val me = self()
        meKind.text = getString(R.string.this_device, kind())
        meName.text = me.name
        meSize.text = getString(R.string.me_size, sizeText(me.width, me.height), me.fps.toString())
    }

    /** Tapping the picture shows or hides the overlay. */
    private fun toggleHud() {
        if (!picture) return
        val open = hud.visibility != View.VISIBLE
        if (open) fillHud()
        hud.visibility = if (open) View.VISIBLE else View.GONE
        Log.i(TAG, if (open) "showing hud" else "showing streaming: the overlay is closed")
    }

    private fun fillHud() {
        hudName.text = peerName()
        val link = linkText(long = false)
        hudLink.text = streamSize?.let { getString(R.string.joined, link, sizeText(it.first, it.second)) } ?: link
    }

    private fun hideKeyboard() {
        hostField.clearFocus()
        getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(root.windowToken, 0)
    }

    /** The PC's name, or its address until it has said its name. */
    private fun peerName(): String = peer?.let { it.name ?: Screens.address(it.host, it.port) } ?: getString(R.string.fact_pc)

    /** A connection to this device's own loopback address goes through the cable (the PC's `adb reverse`). */
    private fun linkText(long: Boolean): String = getString(
        when {
            peer?.let { Screens.isLoopback(it.host) } != true -> R.string.link_wifi
            long -> R.string.link_usb_cable
            else -> R.string.link_usb
        },
    )

    private fun sizeText(width: Int, height: Int): String = getString(R.string.size, width.toString(), height.toString())

    private fun kind(): String = getString(
        if (resources.getBoolean(R.bool.tall_sizes)) R.string.kind_tablet else R.string.kind_phone,
    )

    // ---- the log ----

    /** One line per view change: "showing <view>: <why>". */
    private fun logShowing(which: Screen) {
        val why = when (which) {
            Screen.SEARCHING -> null
            Screen.FOUND -> "${found.size} PC(s)"
            Screen.CONNECTING -> peer?.let { (it.name?.plus(" at ") ?: "") + "${it.host}:${it.port}" }
            Screen.STREAMING -> streamSize?.let { "${it.first}x${it.second}" }
            Screen.PAIR -> pairing?.reason
            Screen.DROPPED -> (notice as? Notice.Dropped)?.error
            Screen.DROPPED_LIST -> (notice as? Notice.Dropped)?.let { "${it.error} (${found.size} PC(s))" }
            Screen.CLOSED -> (notice as? Notice.Closed)?.reason
            Screen.ERROR -> (notice as? Notice.Failed)?.error
        }
        val text = "showing ${which.name.lowercase()}" + if (why != null) ": $why" else ""
        if (text == showing) return
        showing = text
        Log.i(TAG, text)
    }

    companion object {
        /** Set by the PC's USB watcher (host/src/usb.rs) when it opens the app. */
        const val EXTRA_HOST = "com.ninjakatt.bredvid.HOST"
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
