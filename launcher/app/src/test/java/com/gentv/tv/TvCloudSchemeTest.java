package com.gentv.tv;

import java.io.OutputStream;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.Test;
import static org.junit.Assert.*;

public class TvCloudSchemeTest {
    @Test public void plainHttpOnlyForTheSelfHostedOrigin() {
        String local = "http://192.168.1.10:20270/tv/";
        assertTrue(TvCloud.schemeAllowed(local, local + "wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed(local, "http://192.168.1.11:20270/tv/wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed(local, "http://192.168.1.10:20271/tv/wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed("https://api.example.com/tv/", "http://api.example.com/tv/wallpapers/a.jpg"));
        assertTrue(TvCloud.schemeAllowed("https://api.example.com/tv/", "https://api.example.com/tv/wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed(local, "file:///etc/passwd"));
    }

    @Test public void healthVerificationRequiresGenTvServerIdentity() throws Exception {
        final AtomicReference<String> body = new AtomicReference<>("{\"status\":\"ok\"}");
        final ServerSocket server = new ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"));
        Thread worker = new Thread(() -> {
            for (int i = 0; i < 6; i++) {
                try (Socket socket = server.accept()) {
                    socket.getInputStream().read(new byte[2048]);
                    byte[] bytes = body.get().getBytes(StandardCharsets.UTF_8);
                    String head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                            + bytes.length + "\r\nConnection: close\r\n\r\n";
                    OutputStream out = socket.getOutputStream();
                    out.write(head.getBytes(StandardCharsets.US_ASCII));
                    out.write(bytes);
                    out.flush();
                } catch (Exception ignored) { return; }
            }
        });
        worker.setDaemon(true);
        worker.start();
        try {
            String base = "http://127.0.0.1:" + server.getLocalPort() + "/tv/";
            List<String> candidates = Collections.singletonList(base);
            assertFalse("200 with status ok alone must not be accepted", TvCloud.verifyBase(base, candidates));
            body.set("{\"service\":\"gentv-server\",\"status\":\"ok\",\"version\":\"3.7.39\",\"api_base\":\"" + base + "\"}");
            assertTrue(TvCloud.verifyBase(base, candidates));
            body.set("{\"service\":\"gentv-server\",\"status\":\"ok\",\"version\":\"3.7.39\",\"api_base\":\"http://evil.example/tv/\"}");
            assertFalse("api_base from another host must not be accepted", TvCloud.verifyBase(base, candidates));
            body.set("{\"service\":\"gentv-server\",\"status\":\"ok\",\"version\":\"bad\",\"api_base\":\"" + base + "\"}");
            assertFalse(TvCloud.verifyBase(base, candidates));
        } finally {
            server.close();
        }
    }
}
