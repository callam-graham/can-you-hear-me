package dev.cyhm

import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URLEncoder
import org.json.JSONObject

/** What the server made of a clip. `id` is set when the server saved it to its history. */
data class Dictation(val text: String, val raw: String, val id: String?)

/**
 * The cyhm HTTP API (see `crates/cyhm/src/server.rs`). Calls block, so run
 * them off the main thread.
 */
class Api(private val settings: Settings) {

    fun health() {
        request("GET", "/v1/health", null, null)
    }

    fun dictate(clip: File): Dictation {
        val client = URLEncoder.encode(settings.client.ifEmpty { "phone" }, "UTF-8")
        // MediaRecorder writes AAC in an MPEG-4 container; the server maps
        // audio/mp4 to m4a, which whisper-server converts with ffmpeg.
        val reply = request("POST", "/v1/dictate?client=$client", "audio/mp4", clip.readBytes())
        return Dictation(
            text = reply.optString("text"),
            raw = reply.optString("raw"),
            id = reply.optString("id").ifEmpty { null },
        )
    }

    private fun request(method: String, path: String, contentType: String?, body: ByteArray?): JSONObject {
        val url = URI(settings.serverUrl + path).toURL()
        val connection = url.openConnection() as HttpURLConnection
        try {
            connection.requestMethod = method
            connection.connectTimeout = 5_000
            // Long enough for a cold start on the CPU server plus a long clip.
            connection.readTimeout = 60_000
            connection.setRequestProperty("Authorization", "Bearer ${settings.token}")
            if (body != null) {
                connection.doOutput = true
                connection.setRequestProperty("Content-Type", contentType)
                connection.setFixedLengthStreamingMode(body.size)
                connection.outputStream.use { it.write(body) }
            }
            val status = connection.responseCode
            val stream = if (status in 200..299) connection.inputStream else connection.errorStream
            val text = stream?.bufferedReader()?.use { it.readText() } ?: ""
            val json = runCatching { JSONObject(text) }.getOrNull()
            if (status !in 200..299) {
                val message = json?.optString("error")?.ifEmpty { null } ?: text.take(200).ifEmpty { "no reply" }
                throw IOException("server said $status: $message")
            }
            return json ?: throw IOException("the server's reply was not JSON")
        } finally {
            connection.disconnect()
        }
    }
}

/** True for addresses Tailscale encrypts: its 100.64.0.0/10 range and MagicDNS names. */
fun isTailscale(url: String): Boolean {
    val host = runCatching { URI(url).host }.getOrNull() ?: return false
    if (host.endsWith(".ts.net")) return true
    val octets = host.split('.').mapNotNull { it.toIntOrNull() }
    return octets.size == 4 && octets[0] == 100 && octets[1] in 64..127
}
