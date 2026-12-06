package com.ninjakatt.bredvid

import android.media.MediaCodec
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.view.Surface
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * One streaming session: connects to the host, answers its CHALLENGE with a
 * HELLO (signed with this device's secret for that PC, or carrying a pairing
 * code) and decodes the H.264 stream onto [surface] until [stop] or an error.
 * Wire format: host/src/protocol.rs; pairing: plan/pairing.md.
 */
class StreamClient(
    private val host: String,
    private val port: Int,
    private val surface: Surface,
    private val hello: JSONObject,
    private val deviceId: String,
    /** The code the user typed from the PC's screen, if pairing. */
    private val pairCode: String?,
    private val listener: Listener,
) {
    /** Callbacks arrive on background threads. */
    interface Listener {
        /** The secret this device holds for the PC with [hostId], if any. */
        fun secretFor(hostId: String): ByteArray?

        /**
         * The PC said who it is (its CHALLENGE), before anything else happens:
         * [hostName] is its name, or its address if it gave none.
         */
        fun onHostName(client: StreamClient, hostName: String)

        /** The PC gave this device a new secret; store it, replacing any old one. */
        fun onPaired(client: StreamClient, hostId: String, secret: ByteArray)

        /**
         * The PC wants its pairing code typed in. The session ends right after;
         * the following [onClosed] has no error.
         */
        fun onPairRequired(client: StreamClient, hostName: String, reason: String)

        /**
         * The PC ended the stream on purpose (Disconnect, or it forgot this
         * device; [reason] is "disconnected" or "forgotten"). Don't reconnect by
         * yourself. The session ends right after; the following [onClosed] has no error.
         */
        fun onHostClosed(client: StreamClient, reason: String)

        fun onStreamStart(client: StreamClient, width: Int, height: Int)
        fun onStats(client: StreamClient, text: String)

        /** Called once. [error] is null when the session was stopped on purpose. */
        fun onClosed(client: StreamClient, error: String?)
    }

    @Volatile private var running = true
    @Volatile private var socket: Socket? = null
    @Volatile private var codecError: String? = null
    private var codec: MediaCodec? = null
    private var codecThread: HandlerThread? = null
    private val freeInputs = LinkedBlockingQueue<Int>()
    private var scratch = ByteArray(1 shl 20)

    private val queuedAt = ConcurrentHashMap<Long, Long>()
    private val rendered = AtomicInteger()
    private val decodeNanos = AtomicLong()
    private var bytes = 0L
    private var windowStart = 0L

    fun start() = Thread(::run, "bredvid-net").start()

    fun stop() {
        running = false
        closeSocket()
    }

    private fun run() {
        var error: String? = null
        try {
            Socket().use { s ->
                socket = s
                s.tcpNoDelay = true
                s.connect(InetSocketAddress(host, port), 3000)
                // Generous until the stream starts: a takeover on the PC can take a few seconds.
                s.soTimeout = HANDSHAKE_TIMEOUT_MS
                val input = DataInputStream(BufferedInputStream(s.getInputStream(), 1 shl 16))
                val challenge = readChallenge(input)
                val hostId = challenge.getString("host_id")
                val hostName = challenge.optString("host_name").ifEmpty { host }
                listener.onHostName(this, hostName)
                val nonce = Pairing.unhex(challenge.getString("nonce"))
                    ?: throw IOException("The PC sent a bad challenge")
                val reply = JSONObject(hello.toString()).put("device_id", deviceId)
                listener.secretFor(hostId)?.takeIf { it.isNotEmpty() }?.let {
                    reply.put("auth", Pairing.hex(Pairing.auth(it, nonce, deviceId)))
                }
                pairCode?.let { reply.put("pair_code", it) }
                val payload = reply.toString().toByteArray()
                s.getOutputStream().apply {
                    write(ByteBuffer.allocate(5 + payload.size).put(HELLO).putInt(payload.size).put(payload).array())
                    flush()
                }
                windowStart = SystemClock.elapsedRealtimeNanos()
                while (running) {
                    val type = input.readUnsignedByte()
                    val len = input.readInt()
                    if (len !in 0..MAX_MESSAGE) throw IOException("Bad message length $len")
                    when (type) {
                        PAIRED -> {
                            val json = JSONObject(String(readFully(input, len), 0, len))
                            val secret = Pairing.unhex(json.getString("secret"))
                            if (secret != null && secret.isNotEmpty()) listener.onPaired(this, hostId, secret)
                        }
                        PAIR_REQUIRED -> {
                            // Never forget a stored secret here: anyone can claim to be the PC.
                            val json = JSONObject(String(readFully(input, len), 0, len))
                            listener.onPairRequired(this, hostName, json.optString("reason", "unpaired"))
                            break
                        }
                        STREAM_START -> {
                            val json = JSONObject(String(readFully(input, len), 0, len))
                            val (w, h) = json.getInt("width") to json.getInt("height")
                            startDecoder(w, h)
                            // The PC sends a frame at least every second, even on a still screen, so
                            // silence means the link is dead without a close (e.g. USB pulled).
                            s.soTimeout = STALL_TIMEOUT_MS
                            listener.onStreamStart(this, w, h)
                        }
                        CODEC_CONFIG -> queue(input, len, 0L, MediaCodec.BUFFER_FLAG_CODEC_CONFIG)
                        FRAME -> {
                            val pts = input.readLong()
                            val key = input.readUnsignedByte() and FLAG_KEY != 0
                            queue(input, len - 9, pts, if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
                            bytes += len
                            reportStats()
                        }
                        CLOSE -> {
                            val json = JSONObject(String(readFully(input, len), 0, len))
                            listener.onHostClosed(this, json.optString("reason", "disconnected"))
                            break
                        }
                        ERROR -> throw IOException(String(readFully(input, len), 0, len))
                        else -> readFully(input, len)
                    }
                }
            }
        } catch (e: Exception) {
            if (running) {
                error = codecError ?: when (e) {
                    is EOFException -> "The PC closed the connection"
                    is SocketTimeoutException -> "The connection stalled"
                    else -> e.message ?: e.javaClass.simpleName
                }
            }
        } finally {
            releaseDecoder()
            listener.onClosed(this, error)
        }
    }

    /** The host speaks first: a CHALLENGE (or an ERROR saying why it won't talk). */
    private fun readChallenge(input: DataInputStream): JSONObject {
        val type: Int
        val len: Int
        try {
            type = input.readUnsignedByte()
            len = input.readInt()
        } catch (_: EOFException) {
            // A host from before pairing waits for HELLO, then gives up.
            throw IOException("The PC closed the connection before the handshake; update Bredvid on the PC")
        }
        if (len !in 0..MAX_HANDSHAKE_MESSAGE) throw IOException("Bad message length $len")
        val text = String(readFully(input, len), 0, len)
        return when (type) {
            CHALLENGE -> JSONObject(text)
            ERROR -> throw IOException(text)
            else -> throw IOException("Unexpected message $type from the PC")
        }
    }

    /** Reads one access unit from the socket and hands it to the decoder. */
    private fun queue(input: DataInputStream, len: Int, ptsUs: Long, flags: Int) {
        val data = readFully(input, len)
        val c = codec ?: return
        val index = nextInput() ?: return
        val buf = c.getInputBuffer(index) ?: return
        if (len > buf.capacity()) throw IOException("Frame of $len bytes doesn't fit the decoder")
        buf.clear()
        buf.put(data, 0, len)
        if (flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
            queuedAt[ptsUs] = SystemClock.elapsedRealtimeNanos()
        }
        c.queueInputBuffer(index, 0, len, ptsUs, flags)
    }

    private fun nextInput(): Int? {
        while (running) {
            freeInputs.poll(100, TimeUnit.MILLISECONDS)?.let { return it }
            codecError?.let { throw IOException(it) }
        }
        return null
    }

    private fun readFully(input: DataInputStream, len: Int): ByteArray {
        if (scratch.size < len) scratch = ByteArray(len)
        input.readFully(scratch, 0, len)
        return scratch
    }

    private fun startDecoder(width: Int, height: Int) {
        releaseDecoder()
        val thread = HandlerThread("bredvid-codec").also { it.start() }
        codecThread = thread
        val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        try {
            val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height)
            format.setInteger(MediaFormat.KEY_PRIORITY, 0) // realtime
            val caps = c.codecInfo.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
            if (caps.isFeatureSupported(CodecCapabilities.FEATURE_LowLatency)) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            c.setCallback(callback, Handler(thread.looper))
            c.configure(format, surface, null, 0)
            c.start()
        } catch (e: Exception) {
            c.release()
            throw e
        }
        codec = c
    }

    private val callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
            freeInputs.offer(index)
        }

        override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            queuedAt.remove(info.presentationTimeUs)?.let {
                decodeNanos.addAndGet(SystemClock.elapsedRealtimeNanos() - it)
            }
            rendered.incrementAndGet()
            try {
                codec.releaseOutputBuffer(index, true)
            } catch (_: IllegalStateException) {
                // stop() released the codec on the network thread while this callback was queued.
            }
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            codecError = "Decoder error: ${e.diagnosticInfo}"
            closeSocket() // wakes the network thread, which reports codecError
        }

        override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}
    }

    private fun releaseDecoder() {
        codec?.let {
            try {
                it.stop()
            } catch (_: IllegalStateException) {
            }
            it.release()
        }
        codec = null
        codecThread?.quitSafely()
        codecThread = null
        freeInputs.clear()
        queuedAt.clear()
    }

    private fun reportStats() {
        val now = SystemClock.elapsedRealtimeNanos()
        val elapsed = now - windowStart
        if (elapsed < 1_000_000_000L) return
        val secs = elapsed / 1e9
        val frames = rendered.getAndSet(0)
        val decodeMs = if (frames > 0) decodeNanos.getAndSet(0) / frames / 1e6 else 0.0
        val text = "%.0f fps · %.1f Mbit/s · decode %.1f ms".format(frames / secs, bytes * 8 / secs / 1e6, decodeMs)
        listener.onStats(this, text)
        bytes = 0
        windowStart = now
    }

    private fun closeSocket() {
        try {
            socket?.close()
        } catch (_: IOException) {
        }
    }

    companion object {
        const val PROTO_VERSION = 2
        const val DEFAULT_PORT = 7373
        private const val MAX_MESSAGE = 32 shl 20
        private const val MAX_HANDSHAKE_MESSAGE = 64 shl 10
        private const val HANDSHAKE_TIMEOUT_MS = 10_000
        private const val STALL_TIMEOUT_MS = 3_000
        private const val HELLO: Byte = 1
        private const val STREAM_START = 2
        private const val CODEC_CONFIG = 3
        private const val FRAME = 4
        private const val ERROR = 5
        /** Discovery's USB probe reads this too. */
        const val CHALLENGE = 6
        private const val PAIRED = 7
        private const val PAIR_REQUIRED = 8
        private const val CLOSE = 9
        private const val FLAG_KEY = 1
    }
}
