package com.gentv.tv;

import java.io.BufferedReader;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.InterruptedIOException;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.After;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import static org.junit.Assert.*;

public class ResourceResponseTest {
    @Rule public final TemporaryFolder cache = new TemporaryFolder();
    private ServerSocket server;
    private final List<String> received = new ArrayList<>();
    private String base;
    private PageConnections requests;

    @Before public void start() throws Exception {
        server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"));
        base = "http://127.0.0.1:" + server.getLocalPort() + "/tv/";
        requests = new PageConnections(url -> (HttpURLConnection) new URL(url).openConnection());
    }

    @After public void stop() throws IOException {
        requests.close();
        server.close();
    }

    private static String reply(int status, String location) {
        return "HTTP/1.1 " + status + " Test\r\nConnection: close\r\n"
                + (location == null ? "" : "Location: " + location + "\r\n")
                + (status == 200 ? "Content-Length: 4\r\n\r\ndata" : "Content-Length: 0\r\n\r\n");
    }

    private void serve(String... replies) {
        Thread worker = new Thread(() -> {
            for (String reply : replies) {
                try (Socket socket = server.accept()) {
                    socket.setSoTimeout(5000);
                    BufferedReader in = new BufferedReader(new InputStreamReader(socket.getInputStream(),
                            StandardCharsets.US_ASCII));
                    StringBuilder request = new StringBuilder();
                    String line;
                    while ((line = in.readLine()) != null && !line.isEmpty()) request.append(line).append('\n');
                    synchronized (received) { received.add(request.toString()); }
                    socket.getOutputStream().write(reply.getBytes(StandardCharsets.US_ASCII));
                } catch (IOException closed) { return; }
            }
        });
        worker.setDaemon(true);
        worker.start();
    }

    private String request(int index) {
        synchronized (received) { return received.get(index).toLowerCase(Locale.ROOT); }
    }

    @Test public void httpNasCanRedirectToSignedHttpsWithoutChangingEscapes() throws Exception {
        URL start = new URL(base + "wallpapers/video.mp4");
        String resource = "https://cdn.example.org/bucket/a%2Fb?part=x%2By%3D&key=a+b&key=2";
        URL cdn = TvCloud.resourceTarget(start, resource);
        assertEquals(resource, cdn.toString());
        assertEquals("https://cdn.example.org/bucket/a%2Fb?v=1", TvCloud.resourceTarget(cdn, "?v=1").toString());
        assertEquals("https://img.example.org/image", TvCloud.resourceTarget(cdn, "//img.example.org/image").toString());
        assertEquals(base + "next", TvCloud.resourceTarget(start, "../next").toString());
    }

    @Test public void rejectsCredentialsMalformedLinksOtherPlainHttpAndDowngrades() throws Exception {
        URL start = new URL(base + "wallpapers/video.mp4");
        for (String target : new String[]{null, "", "  ", "http://elsewhere.example.org/video",
                "http://127.0.0.1:1/movie", "https://user@cdn.example.org/x", "https://cdn.example.org:8080/x",
                "https://cdn.example.org/x#fragment", "file:///tmp/x", "ftp://cdn.example.org/x",
                "https://bad host/path", "https:/bad", "https://cdn.example.org/%xx"}) {
            assertThrows(IOException.class, () -> TvCloud.resourceTarget(start, target));
        }
        URL https = new URL("https://cdn.example.org/video");
        assertThrows(IOException.class, () -> TvCloud.resourceTarget(https, base + "video"));
        assertThrows(IOException.class, () -> TvCloud.resourceTarget(https, "http://cdn.example.org/video"));
    }

    @Test public void readsOnlyTheFinalFileThroughAllRedirectCodesAfterFailover() throws Exception {
        serve(reply(302, "next1"), reply(301, "next2"), reply(303, "next3"), reply(307, "next4"),
                reply(308, "/storage/asset?x=one%2Btwo&y=3"), reply(200, null));
        PageConnections active = new PageConnections(url ->
                (HttpURLConnection) new URL(base + "wallpapers/video.mp4").openConnection());
        try (ResourceResponse response = ResourceResponse.open(active, "https://inactive.example.org/tv/wallpapers/video.mp4")) {
            assertEquals(200, response.status);
            assertEquals(4, response.connection.getContentLength());
            assertEquals(TvCloud.DOWNLOAD_READ_TIMEOUT_MS, response.connection.getReadTimeout());
            assertArrayEquals("data".getBytes(StandardCharsets.US_ASCII), TvCloud.read(response.takeBody(), 4));
        } finally { active.close(); }
        assertTrue(request(1).startsWith("get /tv/wallpapers/next1 "));
        assertTrue(request(5).startsWith("get /storage/asset?x=one%2btwo&y=3 "));
        assertTrue(request(5).contains("accept-encoding: identity"));
    }

    @Test public void previewKeepsValidatorsAndReturns304WithoutAnotherRedirect() throws Exception {
        serve(reply(302, "/cache"), reply(304, null), reply(302, "/cache"), reply(304, null));
        String modified = "Fri, 27 Nov 2026 07:00:00 GMT";
        try (ResourceResponse response = ResourceResponse.open(requests, base + "poster", "\"abc\"", modified)) {
            assertEquals(304, response.status);
            assertTrue(request(1).contains("if-none-match: \"abc\""));
            assertFalse(request(1).contains("if-modified-since:"));
        }
        try (ResourceResponse response = ResourceResponse.open(requests, base + "poster", "", modified)) {
            assertEquals(304, response.status);
            assertFalse(request(3).contains("if-none-match:"));
            assertTrue(request(3).contains("if-modified-since: " + modified.toLowerCase(Locale.ROOT)));
        }
    }

    @Test public void loopsAndMissingLocationFailButFinalStatusReachesCaller() throws Exception {
        String loop = reply(302, "/tv/loop");
        serve(loop, loop, loop, loop, loop, loop, reply(302, null), reply(403, null));
        assertThrows(IOException.class, () -> ResourceResponse.open(requests, base + "loop"));
        assertTrue(request(5).startsWith("get /tv/loop "));
        assertThrows(IOException.class, () -> ResourceResponse.open(requests, base + "missing"));
        try (ResourceResponse response = ResourceResponse.open(requests, base + "error")) {
            assertEquals(403, response.status);
        }
    }

    @Test public void failedGetRetriesOriginalPathOnceAndKeepsRange() throws Exception {
        serve(reply(302, "/signed/file"), reply(503, null), reply(200, null));
        AtomicInteger switches = new AtomicInteger();
        try (ResourceResponse response = ResourceResponse.withBackup(requests, base + "releases/a.apk",
                c -> c.setRequestProperty("Range", "bytes=5-"), () -> {
                    switches.incrementAndGet();
                    return base + "backup/releases/a.apk";
                })) {
            assertEquals(200, response.status);
        }
        assertEquals(1, switches.get());
        assertTrue(request(2).startsWith("get /tv/backup/releases/a.apk "));
        assertTrue(request(2).contains("range: bytes=5-"));
    }

    @Test public void backupFailureIsFinalAndPageCloseDoesNotSwitch() throws Exception {
        serve(reply(503, null), reply(502, null));
        AtomicInteger switches = new AtomicInteger();
        ResourceResponse.Backup backup = () -> {
            switches.incrementAndGet();
            return base + "backup/extensions";
        };
        try (ResourceResponse response = ResourceResponse.withBackup(requests, base + "extensions", c -> {}, backup)) {
            assertEquals(502, response.status);
        }
        requests.close();
        assertThrows(InterruptedIOException.class,
                () -> ResourceResponse.withBackup(requests, base + "extensions", c -> {}, backup));
        assertEquals(1, switches.get());
    }

    @Test public void connectionErrorRetriesButNotModifiedDoesNot() throws Exception {
        serve(reply(304, null), reply(304, null));
        AtomicInteger switches = new AtomicInteger();
        PageConnections source = new PageConnections(url -> {
            if (url.equals(base + "bad")) throw new IOException("offline");
            return (HttpURLConnection)new URL(url).openConnection();
        });
        try {
            for (String path : new String[]{"bad", "good"}) {
                try (ResourceResponse response = ResourceResponse.withBackup(source, base + path, c -> {}, () -> {
                    switches.incrementAndGet();
                    return base + "good";
                })) {
                    assertEquals(304, response.status);
                }
            }
            assertEquals(1, switches.get());
        } finally { source.close(); }
    }

    private ShareCodeApkRepository.Apk extension() throws Exception {
        String url = base + "releases/demo.apk";
        assertTrue(ExtensionCatalog.allowedApk(url, base, null));
        return ShareCodeApkRepository.pinned("demo.apk", 3,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", new URL(url));
    }

    @Test public void extensionResumesAfterRedirectWithRangeAndValidatorAndChecksFullHash() throws Exception {
        ShareCodeApkRepository.Apk apk = extension();
        File partial = cache.newFile(apk.cacheKey + ".part");
        Files.write(partial.toPath(), new byte[]{'a'});
        try (DataOutputStream out = new DataOutputStream(new FileOutputStream(partial + ".etag"))) {
            out.writeUTF("\"v1\"");
        }
        serve(reply(302, "/store/demo"), reply(307, "final?part=2"),
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-2/3\r\nContent-Length: 2\r\n"
                + "ETag: \"v1\"\r\nConnection: close\r\n\r\nbc");
        File file = new File(cache.getRoot(), "demo.apk");
        ShareCodeApkRepository.download(apk, file, (p, n) -> { });
        assertEquals("abc", new String(Files.readAllBytes(file.toPath()), StandardCharsets.US_ASCII));
        assertTrue(request(2).startsWith("get /store/final?part=2 "));
        for (int i = 0; i < 3; i++) {
            assertTrue(request(i).contains("\nrange: bytes=1-"));
            assertTrue(request(i).contains("\nif-range: \"v1\""));
        }
        assertFalse(partial.exists());
    }

    @Test public void redirectedApkWithWrongHashCannotReachInstaller() throws Exception {
        ShareCodeApkRepository.Apk apk = extension();
        serve(reply(302, "/store/demo"), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 3\r\n\r\nbad");
        File file = new File(cache.getRoot(), "demo.apk");
        assertThrows(IOException.class, () -> ShareCodeApkRepository.download(apk, file, (p, n) -> { }));
        assertTrue(request(1).startsWith("get /store/demo "));
        assertFalse(file.exists());
        assertFalse(new File(cache.getRoot(), apk.cacheKey + ".part").exists());
    }

    @Test public void extensionRejectsPlainHttpOnOtherOriginBeforeRequest() throws Exception {
        ShareCodeApkRepository.Apk apk = extension();
        serve(reply(302, "http://localhost:" + server.getLocalPort() + "/store/demo"));
        File file = new File(cache.getRoot(), "demo.apk");
        IOException error = assertThrows(IOException.class,
                () -> ShareCodeApkRepository.download(apk, file, (p, n) -> { }));
        assertEquals("Unexpected resource redirect", error.getMessage());
        assertFalse(file.exists());
    }

    @Test public void cataloguesCanFollowAnIndexJsonWithoutChangingTheConfiguredApi() throws Exception {
        String body = "{\"categories\":[]}";
        String before = TvCloud.BASE;
        serve(reply(302, "/storage/index.json?rev=17"), "HTTP/1.1 200 OK\r\nConnection: close\r\n"
                + "Content-Type: application/json\r\nContent-Length: " + body.length() + "\r\n\r\n" + body);
        PageConnections api = new PageConnections(url -> (HttpURLConnection) new URL(base + "wallpaper").openConnection());
        assertEquals(0, WallpaperCatalogSnapshot.fetch(api).getJSONArray("categories").length());
        assertTrue(request(1).startsWith("get /storage/index.json?rev=17 "));
        assertTrue(request(1).contains("accept: application/json"));
        assertEquals(before, TvCloud.BASE);
    }

    @Test public void synologyIconIndexAcceptsOnlyHashFileNames() throws Exception {
        String name = new String(new char[64]).replace((char) 0, 'a') + ".png";
        String body = "{\"icons\":[{\"package\":\"example.one\",\"file\":\"" + name
                + "\"},{\"package\":\"example.two\",\"file\":\"../" + name + "\"}]}";
        assertEquals(java.util.Collections.singletonMap("example.one", name), AppIconMirror.parse(body));
    }

    @Test public void nonResourceRequestKeepsTheNoRedirectPolicyOfItsOpener() throws Exception {
        serve(reply(302, "/store/other"));
        PageConnections api = new PageConnections(url -> {
            HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
            c.setInstanceFollowRedirects(false);
            return c;
        });
        try (ResourceResponse response = ResourceResponse.get(api, base + "catalog", false, c -> { })) {
            assertEquals(302, response.status);
        }
    }

    @Test public void closingPageBetweenHopsClosesBodyAndStopsRedirect() throws Exception {
        AtomicInteger closes = new AtomicInteger(), disconnects = new AtomicInteger();
        HttpURLConnection first = new HttpURLConnection(new URL(base + "wallpapers/a")) {
            @Override public void connect() { }
            @Override public boolean usingProxy() { return false; }
            @Override public int getResponseCode() { return 302; }
            @Override public String getHeaderField(String key) { return "/tv/next"; }
            @Override public java.io.InputStream getInputStream() {
                return new java.io.ByteArrayInputStream(new byte[]{1}) {
                    @Override public void close() { closes.incrementAndGet(); }
                };
            }
            @Override public void disconnect() {
                disconnects.incrementAndGet();
                requests.close();
            }
        };
        requests = new PageConnections(url -> first);
        assertThrows(InterruptedIOException.class, () -> ResourceResponse.open(requests, base + "wallpapers/a"));
        assertEquals(1, closes.get());
        assertEquals(1, disconnects.get());
    }
}
