package com.ninjakatt.bredvid

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PairingTest {
    /**
     * The fixed vector from plan/pairing.md, also checked by the host
     * (pairing::tests::auth_matches_the_documented_vector) and Python's hmac.
     */
    @Test
    fun authMatchesTheHostVector() {
        val secret = ByteArray(32) { it.toByte() }
        val nonce = ByteArray(16) { (0xa0 + it).toByte() }
        val auth = Pairing.auth(secret, nonce, "3f2b9c1e-7d4a-4e8b-9a6f-0c1d2e3f4a5b")
        assertEquals("245cf35e61f6945095a14775053d99b85054d08c854410ca8279bbc735b3ec86", Pairing.hex(auth))
    }

    @Test
    fun hexRoundTrip() {
        val bytes = byteArrayOf(0x00, 0x0f, 0xa5.toByte(), 0xff.toByte())
        assertEquals("000fa5ff", Pairing.hex(bytes))
        assertArrayEquals(bytes, Pairing.unhex("000FA5ff"))
        assertArrayEquals(ByteArray(0), Pairing.unhex(""))
        assertNull(Pairing.unhex("abc"))
        assertNull(Pairing.unhex("zz"))
    }
}
