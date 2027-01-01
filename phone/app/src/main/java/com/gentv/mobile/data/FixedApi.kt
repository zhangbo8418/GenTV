package com.gentv.mobile.data

import com.gentv.mobile.BuildConfig
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.contentOrNull

/**
 * The GenTV API bases used for self-update and feedback.
 *
 * A self-hosted GenTVServer bakes its primary and optional backup addresses into
 * `gentv_fixed_api_url.txt` (one per line, APK root, plus `assets/` for older
 * builds) and re-signs the APK. Before trusting a candidate, `select()` checks
 * `/tv/health` for `service=gentv-server`, `status=ok`, a valid version and a
 * matching host — a 200 response from another server or captive portal is rejected.
 * Builds without the file fall back to `-PgentvApiBaseUrl` (empty in public builds).
 */
object FixedApi {
    val bases: List<String> = resolve()
    @Volatile var base: String = bases.firstOrNull() ?: ""
    private var lastVerifyMs = 0L

    private fun resolve(): List<String> {
        val configured = BuildConfig.API_BASE_URL
        val pinned = runCatching {
            val loader = FixedApi::class.java.classLoader
            val stream = loader?.getResourceAsStream("gentv_fixed_api_url.txt")
                ?: loader?.getResourceAsStream("assets/gentv_fixed_api_url.txt")
                ?: return@runCatching ""
            stream.use { input: InputStream ->
                val text = input.readBytes().toString(Charsets.UTF_8).trim()
                if (text.isNotEmpty() && !text.startsWith("__")) text else ""
            }
        }.getOrDefault("")
        val source = if (pinned.isNotEmpty()) pinned else configured
        return source.split(Regex("[\\r\\n]+")).map { it.trim() }
            .filter { it.startsWith("http://") || it.startsWith("https://") }
            .map { if (it.endsWith("/")) it else "$it/" }
            .distinct()
    }

    /** Verify a candidate is genuinely this GenTV Server API, not an arbitrary 200 page. */
    internal fun verify(candidate: String, candidates: List<String> = bases): Boolean {
        val connection = URL(candidate).openConnection() as HttpURLConnection
        return try {
            connection.connectTimeout = 5000
            connection.readTimeout = 8000
            connection.instanceFollowRedirects = false
            connection.setRequestProperty("User-Agent", "GenTV/")
            if (connection.responseCode != 200) return false
            val body = connection.inputStream.use { it.readBytes().toString(Charsets.UTF_8) }
            if (body.length > 4096) return false
            val o = Json.parseToJsonElement(body).jsonObject
            if (o["service"]?.jsonPrimitive?.contentOrNull != "gentv-server"
                || o["status"]?.jsonPrimitive?.contentOrNull != "ok") return false
            val version = o["version"]?.jsonPrimitive?.contentOrNull ?: return false
            if (!Regex("\\d+\\.\\d+\\.\\d+.*").matches(version)) return false
            val reported = o["api_base"]?.jsonPrimitive?.contentOrNull ?: return false
            if (!reported.endsWith("/tv/")) return false
            val host = URI(reported).host ?: return false
            val scheme = URI(reported).scheme ?: return false
            if (scheme != "http" && scheme != "https") return false
            candidates.any { URI(it).host.equals(host, ignoreCase = true) }
        } catch (e: Exception) {
            false
        } finally {
            connection.disconnect()
        }
    }

    @Synchronized
    fun select(force: Boolean = false): String {
        if (bases.isEmpty()) return ""
        if (bases.size == 1) return bases[0]
        val now = System.currentTimeMillis()
        if (!force && base.isNotEmpty() && now - lastVerifyMs < 60_000L) return base
        for (candidate in bases) {
            if (verify(candidate)) {
                base = candidate
                lastVerifyMs = now
                return candidate
            }
        }
        lastVerifyMs = now
        return base
    }
}
