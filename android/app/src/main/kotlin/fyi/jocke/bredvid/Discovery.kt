package fyi.jocke.bredvid

import android.os.SystemClock
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException

/** A PC that answered the discovery broadcast. */
data class FoundPc(val name: String, val address: String, val port: Int) {
    val target get() = "$address:$port"
}

/**
 * Finds PCs running the host on the local network: broadcasts a query over
 * UDP and collects the answers. Protocol: host/src/discovery.rs.
 */
object Discovery {
    private val QUERY = "bredvid?".toByteArray()

    /** Blocks for about [timeoutMs]; call it off the main thread. */
    fun scan(port: Int = StreamClient.DEFAULT_PORT, timeoutMs: Long = 600): List<FoundPc> {
        val found = LinkedHashMap<String, FoundPc>()
        DatagramSocket().use { s ->
            s.broadcast = true
            s.soTimeout = 100
            for (dest in broadcastAddresses()) {
                try {
                    s.send(DatagramPacket(QUERY, QUERY.size, dest, port))
                } catch (_: IOException) {
                }
            }
            val buf = ByteArray(2048)
            val end = SystemClock.elapsedRealtime() + timeoutMs
            while (SystemClock.elapsedRealtime() < end) {
                val packet = DatagramPacket(buf, buf.size)
                try {
                    s.receive(packet)
                } catch (_: SocketTimeoutException) {
                    continue
                }
                val address = packet.address.hostAddress ?: continue
                try {
                    val json = JSONObject(String(packet.data, 0, packet.length))
                    if (json.optInt("proto") != StreamClient.PROTO_VERSION) continue
                    val name = json.optString("name", address)
                    // A PC on both Ethernet and Wi-Fi answers twice; keep the first (fastest) answer.
                    found.putIfAbsent(name, FoundPc(name, address, json.optInt("port", port)))
                } catch (_: JSONException) {
                }
            }
        }
        return found.values.toList()
    }

    /** 255.255.255.255 plus each network's own broadcast address; some devices only send on the latter. */
    private fun broadcastAddresses(): List<InetAddress> {
        val list = mutableListOf(InetAddress.getByName("255.255.255.255"))
        try {
            for (iface in NetworkInterface.getNetworkInterfaces()) {
                if (!iface.isUp || iface.isLoopback) continue
                iface.interfaceAddresses.mapNotNullTo(list) { it.broadcast }
            }
        } catch (_: IOException) {
        }
        return list.distinct()
    }
}
