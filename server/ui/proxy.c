/*
 * GenTVServer DSM CGI reverse proxy.
 *
 * Verifies the DSM login session, reads the active backend port from ui-port.txt
 * (published on startup and each successful port change) and forwards the request to
 * 127.0.0.1:<port>. Responses are streamed back binary-safely so APK downloads
 * also work through the DSM webman iframe.
 */
#include <arpa/inet.h>
#include <ctype.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#define HEADER_LIMIT (64 * 1024)
#define IO_CHUNK 16384

static const char *auth_cgi_path(void) {
    const char *env = getenv("GENTV_AUTH_CGI");
    return (env && *env) ? env : "/usr/syno/synoman/webman/modules/authenticate.cgi";
}

static int is_logged_in(void) {
    char buf[512];
    size_t n;
    FILE *fp = popen(auth_cgi_path(), "r");
    if (!fp) return 0;
    n = fread(buf, 1, sizeof(buf) - 1, fp);
    pclose(fp);
    buf[n] = '\0';
    while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r' ||
                     buf[n - 1] == ' ' || buf[n - 1] == '\t')) {
        buf[--n] = '\0';
    }
    return n > 0;
}

/* Progress polls carry a short-lived backend-issued token in `pt`. The backend
 * validates it; skipping authenticate.cgi here removes DSM's per-request auth
 * cost for 2.5s polling. All other endpoints still require a DSM login. */
static int fast_progress_request(const char *path_info, const char *query) {
    const char *p;
    if (!path_info || strcmp(path_info, "/api/admin/progress") != 0) return 0;
    if (!query || !*query) return 0;
    p = query;
    while (*p) {
        const char *end = strchr(p, '&');
        size_t len;
        if (!end) end = p + strlen(p);
        len = (size_t)(end - p);
        if (len > 3 && strncmp(p, "pt=", 3) == 0) return 1;
        if (!*end) break;
        p = end + 1;
    }
    return 0;
}

static void fail(int status, const char *reason, const char *message) {
    printf("Status: %d %s\r\n", status, reason);
    printf("Content-Type: application/json; charset=utf-8\r\n");
    printf("Cache-Control: no-store\r\n\r\n");
    printf("{\"ok\":false,\"error\":\"%s\"}", message);
}

static int port_from_file(const char *path) {
    char buf[64];
    FILE *fp = fopen(path, "r");
    if (!fp) return 0;
    if (!fgets(buf, sizeof(buf), fp)) {
        fclose(fp);
        return 0;
    }
    fclose(fp);
    int port = atoi(buf);
    return (port > 0 && port <= 65535) ? port : 0;
}

static int read_port(void) {
    char path[2048];
    const char *env = getenv("GENTV_UI_PORT_FILE");
    if (env && *env) return port_from_file(env);

    /* Canonical location written by the listening server (package var is writable). */
    int port = port_from_file("/var/packages/GenTVServer/var/ui-port.txt");
    if (port) return port;

    const char *script = getenv("SCRIPT_FILENAME");
    if (script && *script) {
        snprintf(path, sizeof(path), "%s", script);
        char *slash = strrchr(path, '/');
        if (slash) {
            snprintf(slash, sizeof(path) - (size_t)(slash - path), "/port.txt");
            port = port_from_file(path);
            if (port) return port;
        }
    }
    return 0;
}

static int send_all(int fd, const char *data, size_t len) {
    while (len > 0) {
        ssize_t n = send(fd, data, len, 0);
        if (n <= 0) return -1;
        data += n;
        len -= (size_t)n;
    }
    return 0;
}

/* Extract a header value (case-insensitive) from raw header block. */
static int header_value(const char *headers, size_t len, const char *name,
                        char *out, size_t cap) {
    size_t nlen = strlen(name);
    size_t i = 0;
    while (i < len) {
        size_t start = i;
        while (i < len && headers[i] != '\n') i++;
        size_t end = i;
        if (end > start && headers[end - 1] == '\r') end--;
        if (end - start > nlen && strncasecmp(headers + start, name, nlen) == 0 &&
            headers[start + nlen] == ':') {
            size_t v = start + nlen + 1;
            while (v < end && (headers[v] == ' ' || headers[v] == '\t')) v++;
            size_t vlen = end - v;
            if (vlen >= cap) vlen = cap - 1;
            memcpy(out, headers + v, vlen);
            out[vlen] = '\0';
            return 1;
        }
        if (i < len && headers[i] == '\n') i++;
    }
    return 0;
}

int main(void) {
    const char *method = getenv("REQUEST_METHOD");
    const char *path_info = getenv("PATH_INFO");
    const char *query = getenv("QUERY_STRING");
    const char *content_type = getenv("CONTENT_TYPE");
    const char *accept = getenv("HTTP_ACCEPT");
    const char *authorization = getenv("HTTP_AUTHORIZATION");
    const char *content_length_str = getenv("CONTENT_LENGTH");
    int port;
    int sock;
    struct sockaddr_in addr;
    struct timeval tv;
    char *request = NULL;
    char *resp = NULL;
    size_t resp_len = 0;
    size_t header_end = 0;
    size_t cap = 0;
    size_t req_cap;

    if (!method || !*method) method = "GET";

    if (!fast_progress_request(path_info, query) && !is_logged_in()) {
        fail(401, "Unauthorized", "需要登录 DSM 后才能访问管理接口");
        return 0;
    }

    port = read_port();
    if (!port) {
        fail(503, "Service Unavailable", "未找到后端端口配置，请重启 GenTVServer 套件");
        return 0;
    }

    if (!path_info || !*path_info) path_info = "/";
    if (authorization == NULL) authorization = getenv("REDIRECT_HTTP_AUTHORIZATION");

    sock = socket(AF_INET, SOCK_STREAM, 0);
    if (sock < 0) {
        fail(502, "Bad Gateway", "无法创建套接字");
        return 0;
    }
    tv.tv_sec = 300;
    tv.tv_usec = 0;
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
    setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));

    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons((uint16_t)port);
    addr.sin_addr.s_addr = inet_addr("127.0.0.1");
    if (connect(sock, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        close(sock);
        fail(502, "Bad Gateway", "无法连接本机 GenTV 后端服务");
        return 0;
    }

    req_cap = strlen(method) + strlen(path_info) + (query ? strlen(query) : 0) +
              (content_type ? strlen(content_type) : 0) +
              (accept ? strlen(accept) : 0) +
              (authorization ? strlen(authorization) : 0) + 512;
    request = (char *)malloc(req_cap);
    if (!request) {
        close(sock);
        fail(500, "Internal Server Error", "内存不足");
        return 0;
    }

    {
        int n = snprintf(request, req_cap,
            "%s %s%s%s HTTP/1.1\r\n"
            "Host: 127.0.0.1:%d\r\n"
            "Connection: close\r\n"
            "Accept: %s\r\n",
            method, path_info,
            (query && *query) ? "?" : "", (query && *query) ? query : "",
            port, (accept && *accept) ? accept : "*/*");
        if (content_type && *content_type) {
            n += snprintf(request + n, req_cap - (size_t)n,
                          "Content-Type: %s\r\n", content_type);
        }
        if (authorization && *authorization) {
            n += snprintf(request + n, req_cap - (size_t)n,
                          "Authorization: %s\r\n", authorization);
        }
        if (content_length_str && atoi(content_length_str) > 0) {
            n += snprintf(request + n, req_cap - (size_t)n,
                          "Content-Length: %s\r\n", content_length_str);
        }
        n += snprintf(request + n, req_cap - (size_t)n, "\r\n");
        if (send_all(sock, request, (size_t)n) != 0) {
            free(request);
            close(sock);
            fail(502, "Bad Gateway", "发送请求到后端失败");
            return 0;
        }
    }
    free(request);

    if (content_length_str) {
        int remaining = atoi(content_length_str);
        char buf[IO_CHUNK];
        while (remaining > 0) {
            size_t want = (size_t)remaining < sizeof(buf) ? (size_t)remaining : sizeof(buf);
            size_t got = fread(buf, 1, want, stdin);
            if (got == 0) break;
            if (send_all(sock, buf, got) != 0) break;
            remaining -= (int)got;
        }
    }

    resp = (char *)malloc(HEADER_LIMIT + 1);
    if (!resp) {
        close(sock);
        fail(500, "Internal Server Error", "内存不足");
        return 0;
    }
    cap = HEADER_LIMIT;

    while (header_end == 0 && resp_len < cap) {
        ssize_t n = recv(sock, resp + resp_len, cap - resp_len, 0);
        if (n <= 0) break;
        resp_len += (size_t)n;
        resp[resp_len] = '\0';
        char *mark = strstr(resp, "\r\n\r\n");
        if (mark) header_end = (size_t)(mark - resp) + 4;
    }
    if (header_end == 0) {
        free(resp);
        close(sock);
        fail(502, "Bad Gateway", "后端响应无效");
        return 0;
    }

    {
        int status_code = 502;
        char reason[128] = "Bad Gateway";
        char ctype[256] = "";
        char disp[512] = "";
        char cache[128] = "";
        char location[1024] = "";
        char *line_end = strstr(resp, "\r\n");
        if (line_end) {
            char *sp = strchr(resp, ' ');
            if (sp && sp < line_end) {
                status_code = atoi(sp + 1);
                char *r = strchr(sp + 1, ' ');
                if (r && r < line_end) {
                    size_t rlen = (size_t)(line_end - r - 1);
                    if (rlen >= sizeof(reason)) rlen = sizeof(reason) - 1;
                    memcpy(reason, r + 1, rlen);
                    reason[rlen] = '\0';
                }
            }
        }
        header_value(resp, header_end, "Content-Type", ctype, sizeof(ctype));
        header_value(resp, header_end, "Content-Disposition", disp, sizeof(disp));
        header_value(resp, header_end, "Cache-Control", cache, sizeof(cache));
        header_value(resp, header_end, "Location", location, sizeof(location));

        if (status_code != 200) printf("Status: %d %s\r\n", status_code, reason);
        printf("Content-Type: %s\r\n",
               ctype[0] ? ctype : "application/json; charset=utf-8");
        if (disp[0]) printf("Content-Disposition: %s\r\n", disp);
        if (cache[0]) printf("Cache-Control: %s\r\n", cache);
        if (location[0]) printf("Location: %s\r\n", location);
        printf("X-Content-Type-Options: nosniff\r\n\r\n");

        if (resp_len > header_end) {
            fwrite(resp + header_end, 1, resp_len - header_end, stdout);
        }
    }
    free(resp);

    {
        char buf[IO_CHUNK];
        ssize_t n;
        while ((n = recv(sock, buf, sizeof(buf), 0)) > 0) {
            fwrite(buf, 1, (size_t)n, stdout);
        }
    }
    fflush(stdout);
    close(sock);
    return 0;
}
