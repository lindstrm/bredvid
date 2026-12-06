package fyi.jocke.bredvid

import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.File
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/**
 * The words of each view, read from the app's strings.xml itself, so a
 * placeholder or a full stop can't go missing unnoticed.
 */
class StringsTest {
    private val strings: Map<String, String> by lazy {
        val file = listOf("src/main/res/values/strings.xml", "app/src/main/res/values/strings.xml")
            .map { File(it) }.first { it.isFile }
        val nodes = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file).getElementsByTagName("string")
        (0 until nodes.length).associate {
            val node = nodes.item(it)
            // What aapt does to a plain string: \' is an apostrophe.
            node.attributes.getNamedItem("name").nodeValue to node.textContent.replace("\\'", "'")
        }
    }

    private fun text(name: String, vararg args: String): String =
        String.format(Locale.ROOT, strings[name] ?: error("no string $name"), *args)

    @Test
    fun nothingFound() {
        assertEquals("Looking for your PC…", text("say_looking"))
        assertEquals("It connects by itself as soon as one answers.", text("line_looking"))
        assertEquals("With a cable", text("hint_cable"))
        assertEquals("Plug it in", text("hint_cable_do"))
        assertEquals("Over Wi-Fi", text("hint_wifi"))
        assertEquals("Start Bredvid on the PC, on this network", text("hint_wifi_do"))
        assertEquals("Or type the PC's address", text("host_hint"))
        assertEquals("Connect", text("connect"))
    }

    @Test
    fun thePcList() {
        assertEquals("1 PC on this network.", text("say_one_pc"))
        assertEquals("2 PCs on this network.", text("say_pcs", "2"))
        assertEquals("Pick the one this tablet should sit beside.", text("line_pick", text("kind_tablet")))
        assertEquals("Pick the one this phone should sit beside.", text("line_pick", text("kind_phone")))
        assertEquals("PCs on this network", text("pcs_found"))
        assertEquals("paired", text("pc_paired"))
        assertEquals("asks for a code once", text("pc_unpaired"))
    }

    @Test
    fun theCorner() {
        assertEquals("This tablet", text("this_device", text("kind_tablet")))
        assertEquals("This phone", text("this_device", text("kind_phone")))
        assertEquals("· 2560×1600 · 60 Hz", text("me_size", text("size", "2560", "1600"), "60"))
    }

    @Test
    fun connecting() {
        assertEquals("Connecting to STUDY-PC…", text("say_connecting", "STUDY-PC"))
        assertEquals("Cancel", text("cancel"))
        assertEquals("PC", text("fact_pc"))
        assertEquals("STUDY-PC · 127.0.0.1", text("joined", "STUDY-PC", "127.0.0.1"))
        assertEquals("Link", text("fact_link"))
        assertEquals("USB cable", text("link_usb_cable"))
        assertEquals("Wi-Fi", text("link_wifi"))
        assertEquals("Asking for", text("fact_asking"))
        assertEquals("2560×1600 at 60 Hz", text("asking_for", text("size", "2560", "1600"), "60"))
    }

    @Test
    fun theOverlay() {
        assertEquals("USB · 2560×1600", text("joined", text("link_usb"), text("size", "2560", "1600")))
        assertEquals("Disconnect", text("disconnect"))
    }

    @Test
    fun theCode() {
        assertEquals("Type the code STUDY-LINUX-01 is showing.", text("say_code", "STUDY-LINUX-01"))
        assertEquals("Delete", text("key_delete"))
        // The PC's four answers, worded as before the new views.
        assertEquals("That code was wrong. Check the code on the PC and try again.", text("pair_wrong_code"))
        assertEquals("That code expired. Enter the new code shown on the PC.", text("pair_expired"))
        assertEquals("Another device is pairing with this PC. Try again in a couple of minutes.", text("pair_busy"))
        assertEquals(
            "Too many wrong codes. Try again once the code on the PC has expired (within two minutes).",
            text("pair_locked"),
        )
    }

    @Test
    fun dropped() {
        assertEquals("Looking for STUDY-PC again…", text("line_looking_again", "STUDY-PC"))
        assertEquals("Was on", text("fact_was_on"))
        assertEquals("Trying", text("fact_trying"))
        assertEquals("USB, then Wi-Fi, for 8 seconds", text("trying", "8"))
    }

    @Test
    fun endedOnThePc() {
        assertEquals("Disconnected from the PC.", text("closed_by_pc"))
        assertEquals(
            "It was ended on STUDY-PC, so this tablet won't reconnect by itself.",
            text("line_closed", "STUDY-PC", text("kind_tablet")),
        )
    }
}
