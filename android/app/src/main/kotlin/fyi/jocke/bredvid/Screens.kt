package fyi.jocke.bredvid

/**
 * What the app shows when: the decisions behind every view, without any
 * Android classes, so they can be unit-tested off the device. MainActivity
 * turns a [Look] into views and strings.xml text.
 *
 * The views' names also appear in logcat as "showing <view>".
 */
enum class Screen(val label: String) {
    /** Scanning, and no PC has answered. */
    SEARCHING("searching"),

    /** The PCs that answered. */
    FOUND("found"),

    /** From connecting until the picture arrives. */
    CONNECTING("connecting"),

    /** The picture: nothing of the app is visible. */
    STREAMING("streaming"),

    /** The PC wants its code typed in. */
    PAIR("pair"),

    /** A stream that had been running dropped. */
    DROPPED("dropped"),

    /** The stream was ended on the PC. */
    CLOSED("closed"),

    /** A connection failed at once, or the PC said no. */
    ERROR("error"),
}

/** The outline around every view before the picture. */
enum class Outline { DASHED, SOLID, WARN, NONE }

/** The small square before the sentence. */
enum class Dot { NONE, WAIT, BUSY, WARN }

/** Which words the sentence uses. [TEXT] is an error's own text. */
enum class Sentence { NONE, LOOKING, ONE_PC, PCS, CONNECTING, CODE, CLOSED, TEXT }

/** The quieter line under the sentence. */
enum class Line { NONE, CONNECTS_BY_ITSELF, PICK, LOOKING_AGAIN, ENDED_ON_PC, REASON }

/** What the right-hand column holds. */
enum class Side { NONE, HINTS, PCS, CONNECTING_FACTS, DROPPED_FACTS, KEYS }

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
    /** The reason the PC gave with PAIR_REQUIRED. */
    val pairReason: String? = null,
    val notice: Notice? = null,
    /** How many PCs the last scan found. */
    val pcs: Int = 0,
    /** elapsedRealtime. */
    val now: Long = 0,
)

/** One view, as MainActivity draws it. */
data class Look(
    val screen: Screen,
    val outline: Outline,
    val dot: Dot,
    val sentence: Sentence,
    val line: Line,
    val side: Side,
    val cancel: Boolean = false,
)

object Screens {
    private val PICTURE = Look(Screen.STREAMING, Outline.NONE, Dot.NONE, Sentence.NONE, Line.NONE, Side.NONE)

    fun look(s: Situation): Look {
        if (s.connecting) {
            return if (s.picture) PICTURE else Look(
                Screen.CONNECTING, Outline.SOLID, Dot.BUSY, Sentence.CONNECTING, Line.NONE, Side.CONNECTING_FACTS, cancel = true,
            )
        }
        if (s.pairing) {
            // Amber whenever the PC gave a reason the app shows.
            val why = pairWhy(s.pairReason) != null
            return Look(
                Screen.PAIR, if (why) Outline.WARN else Outline.DASHED, Dot.NONE, Sentence.CODE,
                if (why) Line.REASON else Line.NONE, Side.KEYS, cancel = true,
            )
        }
        val list = if (s.pcs == 0) Side.HINTS else Side.PCS
        return when (val notice = s.notice) {
            is Notice.Dropped ->
                // One PC would have been connected to already. With several the app
                // can't choose, so it shows them without waiting for the window to end.
                if (s.now < notice.until && s.pcs < 2) {
                    Look(Screen.DROPPED, Outline.WARN, Dot.WARN, Sentence.TEXT, Line.LOOKING_AGAIN, Side.DROPPED_FACTS)
                } else {
                    Look(Screen.DROPPED, Outline.WARN, Dot.WARN, Sentence.TEXT, Line.NONE, list)
                }
            is Notice.Closed -> Look(Screen.CLOSED, Outline.DASHED, Dot.WAIT, Sentence.CLOSED, Line.ENDED_ON_PC, list)
            is Notice.Failed -> Look(Screen.ERROR, Outline.WARN, Dot.NONE, Sentence.TEXT, Line.NONE, list)
            null -> when (s.pcs) {
                0 -> Look(Screen.SEARCHING, Outline.DASHED, Dot.WAIT, Sentence.LOOKING, Line.CONNECTS_BY_ITSELF, Side.HINTS)
                1 -> Look(Screen.FOUND, Outline.DASHED, Dot.WAIT, Sentence.ONE_PC, Line.PICK, Side.PCS)
                else -> Look(Screen.FOUND, Outline.DASHED, Dot.WAIT, Sentence.PCS, Line.PICK, Side.PCS)
            }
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

    /** "This phone" under 600dp on the short side, else "This tablet". */
    fun isPhone(smallestWidthDp: Int): Boolean = smallestWidthDp < 600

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
    private var sent = false

    /** Which of the six places the next digit goes to. */
    val next: Int get() = digits.length

    /**
     * A digit key. Returns the whole code when this was the sixth digit,
     * exactly once; null for every other press.
     */
    fun digit(d: Char): String? {
        if (locked || sent || d !in '0'..'9' || digits.length >= LENGTH) return null
        digits += d
        if (digits.length < LENGTH) return null
        sent = true
        return digits
    }

    /** The Delete key: takes the last digit back, until the code has been sent. */
    fun delete() {
        if (!sent) digits = digits.dropLast(1)
    }

    companion object {
        const val LENGTH = 6
    }
}
