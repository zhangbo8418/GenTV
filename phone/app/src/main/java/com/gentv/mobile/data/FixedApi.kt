package com.gentv.mobile.data

import com.gentv.mobile.BuildConfig
import java.io.InputStream
import java.net.URI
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
        return try {
            val body = ApiGet.json(candidate, 4096, "GenTV/", 5000) ?: return false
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
        }
    }

    internal fun verifiedAlternative(failed: String, candidates: List<String>): String? {
        if (failed !in candidates) return null
        return candidates.firstOrNull { it != failed && verify(it, candidates) }
    }

    @Synchronized
    internal fun afterFailure(failed: String): String? {
        if (bases.size < 2 || failed !in bases) return null
        if (base != failed && base in bases) return base
        val next = verifiedAlternative(failed, bases) ?: return null
        base = next
        lastVerifyMs = System.currentTimeMillis()
        return next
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
