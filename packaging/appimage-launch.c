// Static entry point for AppRun, the controller and WebKit's child processes.
// Never export the private library search path to host tools such as Git.
#define _GNU_SOURCE
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void fail(const char *what) {
    perror(what);
    exit(126);
}

static char *join(const char *root, const char *suffix) {
    char *result;
    if (asprintf(&result, "%s%s", root, suffix) < 0) fail("asprintf");
    return result;
}

static void env(const char *key, const char *value) {
    if (setenv(key, value, 1)) fail(key);
}

int main(int argc, char **argv) {
    char self[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", self, sizeof self);
    if (n < 0 || n == sizeof self) fail("AppImage executable path");
    self[n] = 0;
    char *base = strrchr(self, '/') + 1;
    int entry = !strcmp(base, "AppRun");
    char *root = strdup(self);
    if (!root) fail("strdup");
    *strrchr(root, '/') = 0;
    if (!entry) {
        // WebKit's libexec directory can include a multiarch tuple.
        while (strcmp(strrchr(root, '/') + 1, "usr")) {
            *strrchr(root, '/') = 0;
            if (!*root) return 126;
        }
        *strrchr(root, '/') = 0;
    }
    if (strpbrk(root, ":;")) {
        fputs("AppImage path contains a library search separator\n", stderr);
        return 126;
    }
    char *lib = join(root, "/usr/lib");
    // --inhibit-cache still permits the system default directories.
    // Refuse an incomplete extracted image rather than mix libc versions.
    char *libc = join(lib, "/libc.so.6");
    if (access(libc, R_OK)) fail(libc);
    char *program = entry ? join(root, "/usr/bin/entropy-desktop") : self;
    if (entry || !strcmp(base, "entropy-desktop")) {
        env("APPDIR", root);
        // linuxdeploy rewrites WebKit's libexec paths relative to usr.
        if (chdir(join(root, "/usr"))) fail("AppImage usr directory");
        env("GTK_DATA_PREFIX", root);
        env("GTK_EXE_PREFIX", join(root, "/usr"));
        env("GTK_PATH", join(lib, "/gtk-3.0"));
        env("GTK_IM_MODULE_FILE", join(lib, "/gtk-3.0/3.0.0/immodules.cache"));
        env("GDK_PIXBUF_MODULE_FILE", join(lib, "/gdk-pixbuf-2.0/2.10.0/loaders.cache"));
        env("GIO_MODULE_DIR", join(lib, "/gio/modules"));
        env("GI_TYPELIB_PATH", join(lib, "/girepository-1.0"));
        env("GSETTINGS_SCHEMA_DIR", join(root, "/usr/share/glib-2.0/schemas"));
        const char *data = getenv("XDG_DATA_DIRS");
        env("XDG_DATA_DIRS", join(join(root, "/usr/share:"),
                                  data && *data ? data : "/usr/local/share:/usr/share"));
        if (getenv("APPIMAGE_GTK_THEME")) env("GTK_THEME", getenv("APPIMAGE_GTK_THEME"));
    }
    unsetenv("LD_LIBRARY_PATH");
    unsetenv("LD_PRELOAD");
    unsetenv("LD_AUDIT");
    char **args = calloc((size_t)argc + 7, sizeof *args);
    if (!args) fail("calloc");
    args[0] = join(lib, "/ld-linux-x86-64.so.2");
    args[1] = "--inhibit-cache";
    args[2] = "--library-path";
    args[3] = lib;
    args[4] = "--argv0";
    args[5] = program;
    args[6] = join(program, ".real");
    for (int i = 1; i < argc; ++i) args[i + 6] = argv[i];
    execv(args[0], args);
    fail(args[0]);
}
