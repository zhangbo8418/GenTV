package com.gentv.mobile

import com.gentv.mobile.data.*
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.security.MessageDigest

class UpdateDownloadTest {
    @get:org.junit.Rule val configuredApi = ConfiguredApi()
    @get:Rule val tmp = TemporaryFolder()
    private val bytes = "test apk payload".toByteArray()
    private fun info() = UpdateInfo("1.0.0", "https://api.gentv.app/tv/releases/app.apk", 12,
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }, bytes.size.toLong())

    @Test fun onlyHttpsMobileApiDownloadsAreAllowed() {
        assertTrue(UpdateDownload.allowedUrl(info().url))
        listOf("http://api.gentv.app/mobile/a.apk", "https://evil.test/mobile/a.apk", "https://api.gentv.app.evil/mobile/a.apk",
            "https://api.gentv.app/tv/../a.apk", "https://api.gentv.app/tv/%2e%2e/a.apk", "https://user@api.gentv.app/mobile/a.apk",
            "https://api.gentv.app/other/a.apk").forEach { assertFalse(it, UpdateDownload.allowedUrl(it)) }
    }

    @Test fun buildsWithoutAnApiNeverDownload() {
        UpdateDownload.apiBase = ""
        assertFalse(UpdateDownload.allowedUrl(info().url))
        assertFalse(info().installable)
    }

    @Test fun completeDownloadChecksHashAndReportsProgress() {
        val file = tmp.newFile()
        var progress = 0L
        UpdateDownload.copy(bytes.inputStream(), file, info(), { progress = it }, {})
        assertArrayEquals(bytes, file.readBytes()); assertEquals(bytes.size.toLong(), progress)
    }

    @Test fun truncatedOversizedOrTamperedDataIsDeleted() {
        listOf(bytes.dropLast(1).toByteArray(), bytes + byteArrayOf(0), ByteArray(bytes.size)).forEach { input ->
            val file = tmp.newFile()
            assertThrows(IllegalArgumentException::class.java) { UpdateDownload.copy(input.inputStream(), file, info(), {}, {}) }
            assertFalse(file.exists())
        }
    }

    @Test fun cancellationRemovesPartialDownload() {
        val file = tmp.newFile()
        assertThrows(kotlinx.coroutines.CancellationException::class.java) {
            UpdateDownload.copy(bytes.inputStream(), file, info(), {}, { throw kotlinx.coroutines.CancellationException() })
        }
        assertFalse(file.exists())
    }

    @Test fun parsesMobileContractAndRejectsIncompleteOrUntrustedMetadata() {
        val body = """{"version":"1.0.0","version_code":12,"apk_url":"${info().url}","sha256":"${info().sha256}","size_bytes":${bytes.size},"min_sdk":26}"""
        assertEquals(info(), UpdateCheck.parse(body))
        assertNull(UpdateCheck.parse(body.replace("api.gentv.app", "evil.test")))
        assertNull(UpdateCheck.parse(body.replace(info().sha256, "missing")))
        assertNull(UpdateCheck.parse(body.replace("\"size_bytes\":${bytes.size}", "\"size_bytes\":0")))
    }

    @Test fun updateMustMatchTheInstalledPackageWhenDeclared() {
        val body = """{"packageName":"${BuildConfig.APPLICATION_ID}","version":"1.0.0","version_code":12,"apk_url":"${info().url}","sha256":"${info().sha256}","size_bytes":${bytes.size},"min_sdk":26}"""
        assertEquals(info(), UpdateCheck.parse(body))
        assertNull(UpdateCheck.parse(body.replace(BuildConfig.APPLICATION_ID, "other.app")))
        assertNull(UpdateCheck.parse(body.replace("1.0.0", "1.0.0-debug")))
    }

    @Test fun redirectTargetsMustBePlainHttpOrHttps() {
        assertTrue(UpdateDownload.redirectAllowed("http://192.168.1.20:5246/d/GenTV/apk/gentv-phone.apk"))
        assertTrue(UpdateDownload.redirectAllowed("https://alist.example.com/d/gentv-phone.apk"))
        listOf("ftp://host/a.apk", "file:///tmp/a.apk", "https://user@host/a.apk", "not a url").forEach {
            assertFalse(it, UpdateDownload.redirectAllowed(it))
        }
    }

    @Test fun downloadFollowsServerRedirectToTheExternalApk() {
        val server = com.sun.net.httpserver.HttpServer.create(java.net.InetSocketAddress("127.0.0.1", 0), 0)
        val port = server.address.port
        server.createContext("/tv/releases/app.apk") { exchange ->
            exchange.responseHeaders.add("Location", "http://127.0.0.1:$port/external/gentv-phone.apk")
            exchange.sendResponseHeaders(302, -1); exchange.close()
        }
        server.createContext("/external/gentv-phone.apk") { exchange ->
            exchange.sendResponseHeaders(200, bytes.size.toLong())
            exchange.responseBody.use { it.write(bytes) }
        }
        server.start()
        try {
            UpdateDownload.apiBase = "http://127.0.0.1:$port/tv/"
            val info = UpdateInfo("1.0.0", "http://127.0.0.1:$port/tv/releases/app.apk", 12, info().sha256, bytes.size.toLong())
            assertTrue(info.installable)
            val file = tmp.newFile()
            var progress = 0L
            UpdateDownload.download(info, file, { progress = it }, {})
            assertArrayEquals(bytes, file.readBytes()); assertEquals(bytes.size.toLong(), progress)
        } finally { server.stop(0) }
    }

    @Test fun jsonCheckFollowsIndexAndKeepsSizeAndOriginRules() {
        val server = com.sun.net.httpserver.HttpServer.create(java.net.InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/tv/update") { exchange ->
            exchange.responseHeaders.add("Location", "index.json?revision=1")
            exchange.sendResponseHeaders(302, -1)
            exchange.close()
        }
        server.createContext("/tv/index.json") { exchange ->
            exchange.sendResponseHeaders(200, 2)
            exchange.responseBody.use { it.write("{}".toByteArray()) }
        }
        server.start()
        try {
            val start = "http://127.0.0.1:${server.address.port}/tv/update"
            assertEquals("{}", ApiGet.json(start, 2, "GenTV/"))
            assertNull(ApiGet.json(start, 1, "GenTV/"))
            val next = ApiGet.target(java.net.URL(start), "https://cdn.example.org/index.json?v=a%2Bb")
            assertEquals("https://cdn.example.org/index.json?v=a%2Bb", next.toString())
            assertThrows(IllegalArgumentException::class.java) { ApiGet.target(next, start) }
        } finally { server.stop(0) }
    }

    @Test fun downloadRejectsEndlessRedirects() {
        val server = com.sun.net.httpserver.HttpServer.create(java.net.InetSocketAddress("127.0.0.1", 0), 0)
        val port = server.address.port
        server.createContext("/tv/releases/app.apk") { exchange ->
            exchange.responseHeaders.add("Location", "http://127.0.0.1:$port/tv/releases/app.apk")
            exchange.sendResponseHeaders(302, -1); exchange.close()
        }
        server.start()
        try {
            UpdateDownload.apiBase = "http://127.0.0.1:$port/tv/"
            val info = UpdateInfo("1.0.0", "http://127.0.0.1:$port/tv/releases/app.apk", 12, info().sha256, bytes.size.toLong())
            val file = tmp.newFile()
            assertThrows(IllegalArgumentException::class.java) { UpdateDownload.download(info, file, {}, {}) }
        } finally { server.stop(0) }
    }
}
