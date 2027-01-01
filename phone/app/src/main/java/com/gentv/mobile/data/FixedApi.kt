package com.gentv.mobile.data

import com.gentv.mobile.BuildConfig

/**
 * The GenTV API base used for self-update and feedback.
 *
 * A self-hosted GenTVServer bakes its address into `gentv_fixed_api_url.txt`
 * (APK root, plus `assets/` for older builds) and re-signs the APK, so the
 * phone app talks to that server without rebuilding. Builds without the file
 * fall back to the API base compiled in via `-PgentvApiBaseUrl` (empty in
 * public builds, which keeps cloud features off).
 */
object FixedApi {
    val base: String = resolve()

    private fun resolve(): String {
        val configured = BuildConfig.API_BASE_URL
        val pinned = runCatching {
            val loader = FixedApi::class.java.classLoader
            val stream = loader?.getResourceAsStream("gentv_fixed_api_url.txt")
                ?: loader?.getResourceAsStream("assets/gentv_fixed_api_url.txt")
                ?: return@runCatching null
            stream.use { input ->
                val text = input.readBytes().toString(Charsets.UTF_8).trim()
                if (text.isNotEmpty() && !text.startsWith("__") &&
                    (text.startsWith("http://") || text.startsWith("https://"))) {
                    if (text.endsWith("/")) text else "$text/"
                } else {
                    null
                }
            }
        }.getOrNull()
        return pinned ?: configured
    }
}
