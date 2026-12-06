package com.ninjakatt.bredvid

/**
 * Which view the app shows when: decided without any Android classes, so it
 * can be unit-tested off the device. MainActivity draws the view. The names
 * also appear in logcat as "showing <view>".
 */
enum class Screen {
    /** Scanning, and no PC has answered. */
    SEARCHING,

    /** The PCs that answered. */
    FOUND,

    /** From connecting until the picture arrives. */
    CONNECTING,

    /** The picture: nothing of the app is visible. */
    STREAMING,

    /** The PC wants its code typed in. */
    PAIR,

    /** A stream that had been running dropped, and the app is looking for the PC again. */
    DROPPED,

    /** It dropped and the app is no longer looking by itself: the list, under what happened. */
    DROPPED_LIST,

    /** The stream was ended on the PC. */
    CLOSED,

    /** A connection failed at once, or the PC said no. */
    ERROR,
}

/** Why the PC asked for its code again, when it said so in a way the app has words for. */
enum class PairWhy { WRONG_CODE, EXPIRED, BUSY, LOCKED }

/** Why the list is showing something else than the plain list. Gone as soon as anything connects. */
sealed class Notice {
    /** A stream that ran for a while closed with [error]; the app looks for the PC again until [until] (elapsedRealtime). */
    data class Dropped(val error: String, val until: Long) : Notice()

    /** The PC ended the stream on purpose ([reason] is the PC's word for it). */
    data class Closed(val reason: String) : Notice()

    /** A connection that failed straight away, or the PC's own ERROR text. */
    data class Failed(val error: String) : Notice()
}

/** Everything the choice of view depends on. */
data class Situation(
    /** There is a PC the app is connecting to or streaming from. */
    val connecting: Boolean = false,
    /** That connection has delivered its STREAM_START. */
    val picture: Boolean = false,
    /** A PC asked for its code and the user hasn't answered or cancelled. */
    val pairing: Boolean = false,
    val notice: Notice? = null,
    /** How many PCs the last scan found. */
    val pcs: Int = 0,
    /** elapsedRealtime. */
    val now: Long = 0,
)

object Screens {
    fun pick(s: Situation): Screen = when {
        s.connecting -> if (s.picture) Screen.STREAMING else Screen.CONNECTING
        s.pairing -> Screen.PAIR
        else -> when (val notice = s.notice) {
            // One PC would have been connected to already. With several the app
            // can't choose, so it shows them without waiting for the window to end.
            is Notice.Dropped -> if (s.now < notice.until && s.pcs < 2) Screen.DROPPED else Screen.DROPPED_LIST
            is Notice.Closed -> Screen.CLOSED
            is Notice.Failed -> Screen.ERROR
            null -> if (s.pcs == 0) Screen.SEARCHING else Screen.FOUND
        }
    }

    /** The PAIR_REQUIRED reasons the app has a sentence for ("unpaired" has none: the view itself says it). */
    fun pairWhy(reason: String?): PairWhy? = when (reason) {
        "wrong_code" -> PairWhy.WRONG_CODE
        "expired" -> PairWhy.EXPIRED
        "busy" -> PairWhy.BUSY
        "locked" -> PairWhy.LOCKED
        else -> null
    }

    /**
     * Through the cable: the PC's `adb reverse` makes this device's own
     * loopback address lead to it, so that's what a USB connection goes to.
     */
    fun isLoopback(host: String): Boolean {
        val h = host.trim().removePrefix("[").removeSuffix("]").lowercase()
        return h == "localhost" || h == "::1" || h == "0:0:0:0:0:0:0:1" || (h.startsWith("127.") && h.count { it == '.' } == 3)
    }

    /** The address as the user knows it: the port only when it isn't the usual one. */
    fun address(host: String, port: Int): String = if (port == StreamClient.DEFAULT_PORT) host else "$host:$port"

    /**
     * An error's text as the view's sentence. Nothing is cut; a full stop is
     * added when the text ends without one ("The connection stalled").
     */
    fun asSentence(text: String): String {
        val t = text.trim()
        return if (t.isEmpty() || t.last() in ".!?…") t else "$t."
    }

    /** A sentence this long is set in the smaller size (the mock's h1.long). */
    fun isLong(sentence: String): Boolean = sentence.length > LONG_SENTENCE

    /**
     * A PC's name that stays on one line inside a sentence: no break at its
     * spaces (no-break space) or after its hyphens (word joiner, which has no width).
     */
    fun unbroken(name: String): String = name.replace(' ', '\u00a0').replace("-", "-\u2060")

    /** About two lines of the sentence's full size. */
    private const val LONG_SENTENCE = 48
}

/**
 * The code being typed on the app's own keys. Six digits; the sixth one
 * sends it, so there's no OK key.
 */
class CodeEntry(
    /** The PC refuses every code for now ("locked"): digits do nothing. */
    val locked: Boolean = false,
) {
    var digits = ""
        private set

    /** Which of the six places the next digit goes to. */
    val next: Int get() = digits.length

    /** A digit key. Returns the whole code when this was the sixth digit; null for every other press. */
    fun digit(d: Char): String? {
        if (locked || d !in '0'..'9' || digits.length >= LENGTH) return null
        digits += d
        return digits.takeIf { it.length == LENGTH }
    }

    /** The Delete key: takes the last digit back. */
    fun delete() {
        digits = digits.dropLast(1)
    }

    companion object {
        const val LENGTH = 6
    }
}
