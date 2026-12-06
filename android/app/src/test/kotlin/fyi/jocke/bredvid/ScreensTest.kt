package fyi.jocke.bredvid

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Which view, outline and words each situation gets: the mock's views, one test each. */
class ScreensTest {
    private val stalled = Notice.Dropped("The connection stalled", until = 8_000)

    @Test
    fun nothingFoundIsTheSearchingView() {
        assertEquals(
            Look(Screen.SEARCHING, Outline.DASHED, Dot.WAIT, Sentence.LOOKING, Line.CONNECTS_BY_ITSELF, Side.HINTS),
            Screens.look(Situation(pcs = 0)),
        )
    }

    @Test
    fun theSentenceCountsThePcs() {
        assertEquals(Sentence.LOOKING, Screens.look(Situation(pcs = 0)).sentence)
        assertEquals(Sentence.ONE_PC, Screens.look(Situation(pcs = 1)).sentence)
        assertEquals(Sentence.PCS, Screens.look(Situation(pcs = 2)).sentence)
        assertEquals(Sentence.PCS, Screens.look(Situation(pcs = 21)).sentence)
    }

    @Test
    fun pcsThatAnsweredAreTheFoundView() {
        assertEquals(
            Look(Screen.FOUND, Outline.DASHED, Dot.WAIT, Sentence.PCS, Line.PICK, Side.PCS),
            Screens.look(Situation(pcs = 2)),
        )
        assertEquals(Screen.FOUND, Screens.look(Situation(pcs = 1)).screen)
    }

    @Test
    fun connectingHasASolidOutlineAndCancel() {
        val look = Screens.look(Situation(connecting = true))
        assertEquals(
            Look(Screen.CONNECTING, Outline.SOLID, Dot.BUSY, Sentence.CONNECTING, Line.NONE, Side.CONNECTING_FACTS, cancel = true),
            look,
        )
        // Whatever the list knew before doesn't matter while a connection is being made.
        assertEquals(look, Screens.look(Situation(connecting = true, pcs = 3, notice = Notice.Failed("x"), now = 5)))
    }

    @Test
    fun thePictureLeavesNothingOfTheApp() {
        val look = Screens.look(Situation(connecting = true, picture = true))
        assertEquals(Screen.STREAMING, look.screen)
        assertEquals(Outline.NONE, look.outline)
        assertEquals(Side.NONE, look.side)
        assertFalse(look.cancel)
    }

    /** A new connection for the same PC (the surface came back, a code was sent) is "connecting" again. */
    @Test
    fun aPictureThatIsNoLongerThereIsConnectingAgain() {
        assertEquals(Screen.CONNECTING, Screens.look(Situation(connecting = true, picture = false)).screen)
    }

    @Test
    fun askingForTheCodeTheFirstTimeIsNotAProblem() {
        assertEquals(
            Look(Screen.PAIR, Outline.DASHED, Dot.NONE, Sentence.CODE, Line.NONE, Side.KEYS, cancel = true),
            Screens.look(Situation(pairing = true, pairReason = "unpaired", pcs = 2)),
        )
        // A reason the app has no words for is shown like the first time.
        assertEquals(Outline.DASHED, Screens.look(Situation(pairing = true, pairReason = "something_new")).outline)
        assertEquals(Outline.DASHED, Screens.look(Situation(pairing = true, pairReason = null)).outline)
    }

    @Test
    fun aReasonFromThePcTurnsTheCodeViewAmber() {
        for (reason in listOf("wrong_code", "expired", "busy", "locked")) {
            assertEquals(
                reason,
                Look(Screen.PAIR, Outline.WARN, Dot.NONE, Sentence.CODE, Line.REASON, Side.KEYS, cancel = true),
                Screens.look(Situation(pairing = true, pairReason = reason)),
            )
        }
        assertEquals(PairWhy.WRONG_CODE, Screens.pairWhy("wrong_code"))
        assertEquals(PairWhy.EXPIRED, Screens.pairWhy("expired"))
        assertEquals(PairWhy.BUSY, Screens.pairWhy("busy"))
        assertEquals(PairWhy.LOCKED, Screens.pairWhy("locked"))
        assertEquals(null, Screens.pairWhy("unpaired"))
    }

    @Test
    fun aDroppedStreamShowsItsFactsWhileLookingAgain() {
        assertEquals(
            Look(Screen.DROPPED, Outline.WARN, Dot.WARN, Sentence.TEXT, Line.LOOKING_AGAIN, Side.DROPPED_FACTS),
            Screens.look(Situation(notice = stalled, pcs = 0, now = 1_000)),
        )
        assertEquals(Side.DROPPED_FACTS, Screens.look(Situation(notice = stalled, pcs = 0, now = 7_999)).side)
    }

    @Test
    fun whenTheWindowEndsTheSentenceStaysAndTheListComesBack() {
        assertEquals(
            Look(Screen.DROPPED, Outline.WARN, Dot.WARN, Sentence.TEXT, Line.NONE, Side.HINTS),
            Screens.look(Situation(notice = stalled, pcs = 0, now = 8_000)),
        )
        assertEquals(
            Look(Screen.DROPPED, Outline.WARN, Dot.WARN, Sentence.TEXT, Line.NONE, Side.PCS),
            Screens.look(Situation(notice = stalled, pcs = 1, now = 9_000)),
        )
    }

    /** With several PCs the app can't pick one by itself, so it doesn't make the user wait for the window. */
    @Test
    fun severalPcsWhileLookingAgainAreShownAtOnce() {
        val look = Screens.look(Situation(notice = stalled, pcs = 2, now = 1_000))
        assertEquals(Screen.DROPPED, look.screen)
        assertEquals(Outline.WARN, look.outline)
        assertEquals(Side.PCS, look.side)
        assertEquals(Line.NONE, look.line)
    }

    @Test
    fun endedOnThePcIsPlainAndShowsTheList() {
        assertEquals(
            Look(Screen.CLOSED, Outline.DASHED, Dot.WAIT, Sentence.CLOSED, Line.ENDED_ON_PC, Side.PCS),
            Screens.look(Situation(notice = Notice.Closed("disconnected"), pcs = 1)),
        )
        assertEquals(Side.HINTS, Screens.look(Situation(notice = Notice.Closed("forgotten"), pcs = 0)).side)
    }

    @Test
    fun anErrorStraightAwayIsAmberWithTheListUnderIt() {
        assertEquals(
            Look(Screen.ERROR, Outline.WARN, Dot.NONE, Sentence.TEXT, Line.NONE, Side.PCS),
            Screens.look(Situation(notice = Notice.Failed("The PC closed the connection"), pcs = 2)),
        )
        assertEquals(Side.HINTS, Screens.look(Situation(notice = Notice.Failed("x"), pcs = 0)).side)
    }

    /** Back and Cancel clear the notice: the list, with no message. */
    @Test
    fun backLeadsToThePlainList() {
        assertEquals(Screen.FOUND, Screens.look(Situation(notice = null, pcs = 1)).screen)
        assertEquals(Screen.SEARCHING, Screens.look(Situation(notice = null, pcs = 0)).screen)
    }

    @Test
    fun aShortSideUnder600dpIsAPhone() {
        assertTrue(Screens.isPhone(411)) // Pixel 10 Pro
        assertTrue(Screens.isPhone(599))
        assertFalse(Screens.isPhone(600))
        assertFalse(Screens.isPhone(800)) // Galaxy Tab S6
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
