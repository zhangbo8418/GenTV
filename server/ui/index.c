/*
 * GenTVServer DSM CGI entry point.
 *
 * Authenticates the current DSM session through Synology's authenticate.cgi
 * and then serves the static admin single-page app (index.html) located next
 * to this CGI. The actual API calls are proxied by proxy.cgi to the Rust
 * backend listening on 127.0.0.1:<port>.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *auth_cgi_path(void) {
    const char *env = getenv("GENTV_AUTH_CGI");
    return (env && *env) ? env : "/usr/syno/synoman/webman/modules/authenticate.cgi";
}

static int is_logged_in(char *user, size_t cap) {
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
    if (n == 0) return 0;
    if (user && cap > 0) snprintf(user, cap, "%.*s", (int)(cap - 1), buf);
    return 1;
}

static void ui_dir(char *out, size_t cap) {
    const char *script = getenv("SCRIPT_FILENAME");
    if (script && *script) {
        snprintf(out, cap, "%s", script);
        char *slash = strrchr(out, '/');
        if (slash) {
            *slash = '\0';
            return;
        }
    }
    snprintf(out, cap, "%s", "/var/packages/GenTVServer/target/ui");
}

static void deny(void) {
    printf("Status: 401 Unauthorized\r\n");
    printf("Content-Type: text/html; charset=utf-8\r\n");
    printf("Cache-Control: no-store\r\n\r\n");
    printf("<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\">"
           "<title>GenTV Server</title><style>"
           "body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;"
           "background:#0f172a;color:#cbd5e1;font:14px/1.7 -apple-system,'PingFang SC',sans-serif}"
           ".box{max-width:420px;padding:28px;text-align:center}"
           "h1{font-size:17px;color:#f8fafc;margin:0 0 8px}"
           "a{color:#60a5fa}</style></head><body><div class=\"box\">"
           "<h1>需要登录 DSM</h1>"
           "<p>请先登录 DSM，然后从桌面上的「GenTV Server」图标重新打开管理台。</p>"
           "<p><a href=\"/\">前往 DSM 登录</a></p>"
           "</div></body></html>");
}

int main(void) {
    char user[256];
    char dir[2048];
    char path[2304];
    char buf[8192];
    FILE *fp;
    size_t n;
    const char *method = getenv("REQUEST_METHOD");

    if (method && strcmp(method, "GET") != 0 && strcmp(method, "HEAD") != 0) {
        printf("Status: 405 Method Not Allowed\r\n");
        printf("Content-Type: text/plain; charset=utf-8\r\n\r\n");
        printf("Only GET is supported.\n");
        return 0;
    }

    if (!is_logged_in(user, sizeof(user))) {
        deny();
        return 0;
    }

    ui_dir(dir, sizeof(dir));
    snprintf(path, sizeof(path), "%s/index.html", dir);
    fp = fopen(path, "rb");
    if (!fp) {
        printf("Status: 500 Internal Server Error\r\n");
        printf("Content-Type: text/plain; charset=utf-8\r\n\r\n");
        printf("管理台页面缺失: %s\n", path);
        return 0;
    }

    printf("Content-Type: text/html; charset=utf-8\r\n");
    printf("Cache-Control: no-store\r\n");
    printf("X-Content-Type-Options: nosniff\r\n\r\n");
    if (!method || strcmp(method, "HEAD") != 0) {
        while ((n = fread(buf, 1, sizeof(buf), fp)) > 0) {
            fwrite(buf, 1, n, stdout);
        }
    }
    fclose(fp);
    return 0;
}
