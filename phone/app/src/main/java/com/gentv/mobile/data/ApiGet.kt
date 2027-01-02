package com.gentv.mobile.data

import java.net.HttpURLConnection
import java.net.URL

/** Public GETs only. Health and update responses still pass their original identity checks. */
internal object ApiGet {
    fun json(endpoint: String, limit: Int, agent: String, timeout: Int = 8000): String? = runCatching {
        var url = URL(endpoint)
        for (hop in 0..UpdateDownload.MAX_REDIRECTS) {
            val c = url.openConnection() as HttpURLConnection
            try {
                c.instanceFollowRedirects = false
                c.connectTimeout = timeout
                c.readTimeout = 8000
                c.setRequestProperty("Accept", "application/json")
                c.setRequestProperty("User-Agent", agent)
                when (c.responseCode) {
                    200 -> return c.inputStream.bufferedReader().use { reader ->
                        val buffer = CharArray(limit + 1)
                        var count = 0
                        while (count <= limit) {
                            val n = reader.read(buffer, count, buffer.size - count)
                            if (n < 0) break
                            count += n
                        }
                        if (count > limit) null else String(buffer, 0, count)
                    }
                    301, 302, 303, 307, 308 -> {
                        if (hop == UpdateDownload.MAX_REDIRECTS) return null
                        val location = c.getHeaderField("Location")?.trim()?.takeIf { it.isNotEmpty() } ?: return null
                        url = target(url, location)
                    }
                    else -> return null
                }
            } finally {
                c.disconnect()
            }
        }
        null
    }.getOrNull()

    internal fun target(from: URL, location: String): URL {
        val source = from.toURI()
        val next = source.resolve(if (location.startsWith("?")) source.rawPath + location else location)
        require(next.host != null && next.rawUserInfo == null && next.rawFragment == null)
        val url = next.toURL()
        val same = from.protocol == url.protocol && from.host.equals(url.host, ignoreCase = true) &&
            from.effectivePort() == url.effectivePort()
        require(same || (url.protocol == "https" && url.effectivePort() == 443))
        return url
    }

    private fun URL.effectivePort() = if (port == -1) defaultPort else port
}
