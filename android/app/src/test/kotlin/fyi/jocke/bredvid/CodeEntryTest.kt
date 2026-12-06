package fyi.jocke.bredvid

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** The code typed on the app's own keys. */
class CodeEntryTest {
    @Test
    fun digitsFillThePlacesInOrder() {
        val entry = CodeEntry()
        assertEquals(0, entry.next)
        assertNull(entry.digit('4'))
        assertNull(entry.digit('8'))
        assertNull(entry.digit('2'))
        assertEquals("482", entry.digits)
        assertEquals(3, entry.next)
    }

    @Test
    fun deleteTakesTheLastDigitBack() {
        val entry = CodeEntry()
        entry.digit('4')
        entry.digit('8')
        entry.delete()
        assertEquals("4", entry.digits)
        entry.delete()
        entry.delete() // nothing left: nothing happens
        assertEquals("", entry.digits)
        assertEquals(0, entry.next)
    }

    @Test
    fun theSixthDigitYieldsTheCodeExactlyOnce() {
        val entry = CodeEntry()
        for (d in "48291") assertNull(entry.digit(d))
        assertEquals("482913", entry.digit('3'))
        // A seventh digit is ignored, and so is everything after the code went out.
        assertNull(entry.digit('7'))
        assertNull(entry.digit('3'))
        entry.delete()
        assertNull(entry.digit('3'))
        assertEquals("482913", entry.digits)
    }

    @Test
    fun deletingBeforeTheSixthDigitStillSendsOnlyOnce() {
        val entry = CodeEntry()
        for (d in "48291") entry.digit(d)
        entry.delete()
        assertNull(entry.digit('1'))
        assertEquals("482910", entry.digit('0'))
        assertNull(entry.digit('0'))
    }

    @Test
    fun aCodeKeepsItsLeadingZeros() {
        val entry = CodeEntry()
        for (d in "00012") assertNull(entry.digit(d))
        assertEquals("000123", entry.digit('3'))
    }

    @Test
    fun onlyDigitsCount() {
        val entry = CodeEntry()
        assertNull(entry.digit('a'))
        assertNull(entry.digit(' '))
        assertNull(entry.digit('\u0000'))
        assertNull(entry.digit('\u0663')) // an Arabic-Indic three is not a key the app has
        assertEquals("", entry.digits)
    }

    @Test
    fun lockedIgnoresDigits() {
        val entry = CodeEntry(locked = true)
        for (d in "482913") assertNull(entry.digit(d))
        assertEquals("", entry.digits)
        entry.delete()
        assertEquals("", entry.digits)
    }
}
