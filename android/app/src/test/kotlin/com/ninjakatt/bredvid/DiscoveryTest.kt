package com.ninjakatt.bredvid

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.io.DataOutputStream
import java.net.InetAddress
import java.net.ServerSocket
import kotlin.concurrent.thread

class DiscoveryTest {
    /** A host behind `adb reverse` greets every connection with CHALLENGE (host/src/server.rs). */
    @Test
    fun probeUsbReadsTheHostsChallenge() {
        ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { server ->
            val host = thread {
                server.accept().use { s ->
                    val json = """{"host_id":"0590131f6c7bcab1e07df4ae585955c7","host_name":"DESKTOP-JOCKE","nonce":"a0a1a2a3a4a5a6a7a8a9aaabacadaeaf"}"""
                    val payload = json.toByteArray()
                    DataOutputStream(s.getOutputStream()).apply {
                        writeByte(StreamClient.CHALLENGE)
                        writeInt(payload.size)
                        write(payload)
                        flush()
                    }
                }
            }
            val pc = Discovery.probeUsb(server.localPort)
            host.join()
            assertEquals(FoundPc("DESKTOP-JOCKE", "127.0.0.1", server.localPort, "0590131f6c7bcab1e07df4ae585955c7"), pc)
        }
    }

    @Test
    fun probeUsbIsNullWhenNothingListens() {
        val port = ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { it.localPort }
        assertNull(Discovery.probeUsb(port))
    }

    /** Something else on the port (or an old host that waits for HELLO) isn't a Bredvid PC. */
    @Test
    fun probeUsbIgnoresSilentListeners() {
        ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { server ->
            val host = thread { server.accept().use { Thread.sleep(800) } }
            assertNull(Discovery.probeUsb(server.localPort, timeoutMs = 300))
            host.join()
        }
    }
}
