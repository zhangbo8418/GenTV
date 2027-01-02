package com.gentv.mobile

import com.gentv.mobile.data.FixedApi
import org.junit.Assert.*
import org.junit.Test
import java.net.InetSocketAddress
import java.nio.charset.StandardCharsets

class FixedApiTest {
    @Test fun healthVerificationRejectsWrongServerReturning200() {
        var body = "{\"status\":\"ok\"}"
        val server = com.sun.net.httpserver.HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/tv/") { ex ->
            val bytes = body.toByteArray(StandardCharsets.UTF_8)
            ex.sendResponseHeaders(200, bytes.size.toLong())
            ex.responseBody.use { it.write(bytes) }
        }
        server.start()
        try {
            val base = "http://127.0.0.1:${server.address.port}/tv/"
            val candidates = listOf(base)
            assertFalse("200 with status ok alone must not be accepted", FixedApi.verify(base, candidates))
            body = """{"service":"gentv-server","status":"ok","version":"3.7.39","api_base":"$base"}"""
            assertTrue(FixedApi.verify(base, candidates))
            val failed = base + "primary/"
            assertEquals(base, FixedApi.verifiedAlternative(failed, listOf(failed, base)))
            assertNull(FixedApi.verifiedAlternative(base, candidates))
            assertNull(FixedApi.verifiedAlternative("https://other.invalid/tv/", candidates))
            body = """{"service":"gentv-server","status":"ok","version":"3.7.39","api_base":"http://evil.example/tv/"}"""
            assertNull(FixedApi.verifiedAlternative(failed, listOf(failed, base)))
            assertFalse("api_base from another host must not be accepted", FixedApi.verify(base, candidates))
            body = """{"service":"other-service","status":"ok","version":"3.7.39","api_base":"$base"}"""
            assertFalse(FixedApi.verify(base, candidates))
        } finally {
            server.stop(0)
        }
    }
}
