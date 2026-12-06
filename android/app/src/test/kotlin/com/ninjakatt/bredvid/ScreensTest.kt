package com.ninjakatt.bredvid

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Which view each situation gets. */
class ScreensTest {
    private val stalled = Notice.Dropped("The connection stalled", until = 8_000)

    @Test
    fun theListIsSearchingUntilAPcAnswers() {
        assertEquals(Screen.SEARCHING, Screens.pick(Situation(pcs = 0)))
        assertEquals(Screen.FOUND, Screens.pick(Situation(pcs = 1)))
        assertEquals(Screen.FOUND, Screens.pick(Situation(pcs = 21)))
    }

    @Test
    fun aConnectionIsConnectingUntilItsPictureArrives() {
        assertEquals(Screen.CONNECTING, Screens.pick(Situation(connecting = true)))
        assertEquals(Screen.STREAMING, Screens.pick(Situation(connecting = true, picture = true)))
        // Whatever the list knew before doesn't matter while a connection is being made.
        assertEquals(Screen.CONNECTING, Screens.pick(Situation(connecting = true, pcs = 3, notice = Notice.Failed("x"), now = 5)))
    }

    @Test
    fun aPcAskingForItsCodeIsThePairView() {
        assertEquals(Screen.PAIR, Screens.pick(Situation(pairing = true, pcs = 2)))
        assertEquals(Screen.PAIR, Screens.pick(Situation(pairing = true, notice = stalled, now = 1_000)))
    }

    @Test
    fun onlyTheFourReasonsHaveWords() {
        assertEquals(PairWhy.WRONG_CODE, Screens.pairWhy("wrong_code"))
        assertEquals(PairWhy.EXPIRED, Screens.pairWhy("expired"))
        assertEquals(PairWhy.BUSY, Screens.pairWhy("busy"))
        assertEquals(PairWhy.LOCKED, Screens.pairWhy("locked"))
        assertEquals(null, Screens.pairWhy("unpaired"))
        assertEquals(null, Screens.pairWhy("something_new"))
        assertEquals(null, Screens.pairWhy(null))
    }

    @Test
    fun aDroppedStreamLooksAgainUntilTheWindowEnds() {
        assertEquals(Screen.DROPPED, Screens.pick(Situation(notice = stalled, pcs = 0, now = 1_000)))
        assertEquals(Screen.DROPPED, Screens.pick(Situation(notice = stalled, pcs = 0, now = 7_999)))
        assertEquals(Screen.DROPPED_LIST, Screens.pick(Situation(notice = stalled, pcs = 0, now = 8_000)))
        assertEquals(Screen.DROPPED_LIST, Screens.pick(Situation(notice = stalled, pcs = 1, now = 9_000)))
    }

    /** With several PCs the app can't pick one by itself, so it doesn't make the user wait for the window. */
    @Test
    fun severalPcsWhileLookingAgainAreShownAtOnce() {
        assertEquals(Screen.DROPPED_LIST, Screens.pick(Situation(notice = stalled, pcs = 2, now = 1_000)))
    }

    @Test
    fun endedOnThePcAndAnErrorKeepTheirViewWhateverTheScanFinds() {
        for (pcs in listOf(0, 1, 2)) {
            assertEquals(Screen.CLOSED, Screens.pick(Situation(notice = Notice.Closed("disconnected"), pcs = pcs)))
            assertEquals(Screen.ERROR, Screens.pick(Situation(notice = Notice.Failed("The PC closed the connection"), pcs = pcs)))
        }
    }

    @Test
    fun loopbackIsTheCable() {
        for (host in listOf("127.0.0.1", "127.1.2.3", "localhost", "LOCALHOST", "::1", "[::1]")) {
            assertTrue(host, Screens.isLoopback(host))
        }
        for (host in listOf("192.168.1.10", "192.168.127.1", "127.example.com", "study-pc", "")) {
            assertFalse(host, Screens.isLoopback(host))
        }
    }

    @Test
    fun theAddressShowsItsPortOnlyWhenUnusual() {
        assertEquals("192.168.1.10", Screens.address("192.168.1.10", StreamClient.DEFAULT_PORT))
        assertEquals("192.168.1.10:7000", Screens.address("192.168.1.10", 7000))
    }

    @Test
    fun anErrorBecomesASentenceWithoutLosingAWord() {
        assertEquals("The connection stalled.", Screens.asSentence("The connection stalled"))
        assertEquals("The connection stalled.", Screens.asSentence(" The connection stalled. "))
        assertEquals("Really?", Screens.asSentence("Really?"))
        assertEquals("", Screens.asSentence(""))
        val fromThePc = "Windows is asking to let Bredvid add 2560x1600 to the virtual display. Allow it on the PC, then connect again."
        assertEquals(fromThePc, Screens.asSentence(fromThePc))
    }

    @Test
    fun onlyALongSentenceGetsTheSmallerSize() {
        assertFalse(Screens.isLong("The connection stalled."))
        assertFalse(Screens.isLong("The PC closed the connection."))
        assertTrue(Screens.isLong("Windows is asking to let Bredvid add 2560x1600 to the virtual display. Allow it on the PC, then connect again."))
    }

    @Test
    fun aPcsNameStaysOnOneLine() {
        assertEquals("STUDY-\u2060PC", Screens.unbroken("STUDY-PC"))
        assertEquals("STUDY-\u2060LINUX-\u206001", Screens.unbroken("STUDY-LINUX-01"))
        assertEquals("My\u00a0PC", Screens.unbroken("My PC"))
        assertEquals("192.168.1.10", Screens.unbroken("192.168.1.10"))
    }
}
