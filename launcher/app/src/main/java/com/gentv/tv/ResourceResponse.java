package com.gentv.tv;

import java.io.Closeable;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;

/** A file GET that can follow short-lived storage links from the configured server. */
final class ResourceResponse implements Closeable {
    static final int MAX_REDIRECTS = 5;
    private final PageConnections requests;
    private final HttpResponse response;
    final HttpURLConnection connection;
    final int status;

    private ResourceResponse(PageConnections requests, HttpURLConnection connection, HttpResponse response, int status) {
        this.requests = requests;
        this.connection = connection;
        this.response = response;
        this.status = status;
    }

    static ResourceResponse open(String url) throws IOException {
        return open(new PageConnections(TvCloud::open), url);
    }

    static ResourceResponse open(PageConnections requests, String url) throws IOException {
        return open(requests, url, "", "");
    }

    static ResourceResponse open(PageConnections requests, String url, String etag, String modified) throws IOException {
        return get(requests, url, true, c -> {
            c.setReadTimeout(TvCloud.DOWNLOAD_READ_TIMEOUT_MS);
            if (!etag.isEmpty()) c.setRequestProperty("If-None-Match", etag);
            else if (!modified.isEmpty()) c.setRequestProperty("If-Modified-Since", modified);
        });
    }

    static ResourceResponse json(PageConnections requests, String url) throws IOException {
        return get(requests, url, true, c -> c.setRequestProperty("Accept", "application/json"));
    }

    static boolean redirect(int code) {
        return code == 301 || code == 302 || code == 303 || code == 307 || code == 308;
    }

    interface Setup { void apply(HttpURLConnection connection) throws IOException; }

    /** Register each connection before waiting for headers. Other routes retain their opener's redirect policy. */
    static ResourceResponse get(PageConnections requests, String url, boolean followStorageLinks, Setup setup)
            throws IOException {
        HttpURLConnection c = requests.open(url);
        for (int redirects = 0; ; redirects++) {
            HttpResponse response = new HttpResponse(c);
            boolean handedOff = false;
            URL from = c.getURL();
            String location;
            try {
                if (followStorageLinks) c.setInstanceFollowRedirects(false);
                c.setRequestProperty("Accept-Encoding", "identity");
                setup.apply(c);
                int code = response.status();
                if (!followStorageLinks || !redirect(code)) {
                    handedOff = true;
                    return new ResourceResponse(requests, c, response, code);
                }
                if (redirects == MAX_REDIRECTS) throw new IOException("Too many resource redirects");
                location = c.getHeaderField("Location");
            } finally {
                if (!handedOff) {
                    response.close();
                    requests.release(c);
                }
            }
            c = requests.open(location, target -> TvCloud.openResourceRedirect(from, target));
        }
    }

    InputStream takeBody() throws IOException { return response.takeBody(); }

    @Override public void close() {
        response.close();
        requests.release(connection);
    }
}
