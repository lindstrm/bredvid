package com.ninjakatt.bredvid

import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * The app's half of pairing (host/src/pairing.rs, plan/pairing.md): the
 * HMAC that proves this device holds the secret a PC gave it, and the hex
 * encoding every binary value uses on the wire. Plain JVM code, so it can
 * be unit-tested off the device.
 */
object Pairing {
    private val CONTEXT = "bredvid-auth-1".toByteArray(Charsets.UTF_8)
    private const val DIGITS = "0123456789abcdef"

    /** HMAC-SHA256(key = secret, "bredvid-auth-1" || nonce || utf8(deviceId)). */
    fun auth(secret: ByteArray, nonce: ByteArray, deviceId: String): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(secret, "HmacSHA256"))
        mac.update(CONTEXT)
        mac.update(nonce)
        return mac.doFinal(deviceId.toByteArray(Charsets.UTF_8))
    }

    /** Lowercase hex (no locale involved, unlike String.format). */
    fun hex(bytes: ByteArray): String {
        val out = StringBuilder(bytes.size * 2)
        for (b in bytes) {
            val v = b.toInt() and 0xff
            out.append(DIGITS[v shr 4]).append(DIGITS[v and 15])
        }
        return out.toString()
    }

    /** Parses hex (either case); null unless it's an even number of hex digits. */
    fun unhex(text: String): ByteArray? {
        if (text.length % 2 != 0) return null
        val out = ByteArray(text.length / 2)
        for (i in out.indices) {
            val hi = Character.digit(text[2 * i], 16)
            val lo = Character.digit(text[2 * i + 1], 16)
            if (hi < 0 || lo < 0) return null
            out[i] = ((hi shl 4) or lo).toByte()
        }
        return out
    }
}
