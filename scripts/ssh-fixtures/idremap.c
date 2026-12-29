#include <dlfcn.h>

#define _GNU_SOURCE
#include <sys/types.h>
#include <grp.h>
#include <errno.h>
#include <unistd.h>

/*
 * The fixture runs sshd in an unprivileged user namespace where only id 0
 * is mapped: the kernel refuses every setgroups call, and unmapped ids such
 * as the nobody (65534) privsep drop target cannot be set. This shim keeps
 * a per-process record of the ids sshd requests and reports them back, so
 * the drop and its verification pass while the process keeps running with
 * the mapped root ids.
 *
 * sshd's permanently_set_uid() self-tests demand that restoring the old id
 * fails, so single-id setters fail in exactly the cases an irreversible drop
 * would produce: restoring nobody, restoring root after a permanent drop
 * (setresuid/setresgid), and restoring root while already root. Temporary
 * switches (seteuid/setegid, used by the monitor for per-user file checks)
 * stay reversible so restore_uid() works.
 */

static uid_t cur_uid = 0;
static gid_t cur_gid = 0;
static int uid_perm = 0;
static int gid_perm = 0;

static int set_one_uid(uid_t u, uid_t cur, int perm);
static int set_one_gid(gid_t g, gid_t cur, int perm);

int setresuid(uid_t r, uid_t e, uid_t s) { (void)e; (void)s; cur_uid = r; uid_perm = 1; return 0; }
int setresgid(gid_t r, gid_t e, gid_t s) { (void)e; (void)s; cur_gid = r; gid_perm = 1; return 0; }

int setuid(uid_t u)  { return set_one_uid(u, cur_uid, uid_perm); }
int setgid(gid_t g)  { return set_one_gid(g, cur_gid, gid_perm); }
int seteuid(uid_t u) { return set_one_uid(u, cur_uid, uid_perm); }
int setegid(gid_t g) { return set_one_gid(g, cur_gid, gid_perm); }

static int set_one_uid(uid_t u, uid_t cur, int perm) {
	if (u == 65534) {
		errno = EPERM;
		return -1; /* never actually drop to nobody */
	}
	if (u == 0 && perm) {
		errno = EPERM;
		return -1; /* restoration after a permanent drop must fail */
	}
	cur_uid = u;
	uid_perm = 0;
	return 0;
}

static int set_one_gid(gid_t g, gid_t cur, int perm) {
	if (g == 65534) {
		errno = EPERM;
		return -1;
	}
	if (g == 0 && perm) {
		errno = EPERM;
		return -1;
	}
	cur_gid = g;
	gid_perm = 0;
	return 0;
}

int setgroups(size_t n, const gid_t *l) { (void)n; (void)l; return 0; }
int initgroups(const char *n, gid_t g) { (void)n; (void)g; return 0; }

/*
 * A forked child inherits the perm flags, but sshd's session child must be
 * able to setgid() to the session user's gid (do_setusercontext) while the
 * privsep child's restoration self-test must not. Reset the flags in the
 * child so only drops performed by the process itself count.
 */
pid_t fork(void) {
	static pid_t (*real_fork)(void);
	pid_t p;
	if (!real_fork)
		real_fork = dlsym(RTLD_NEXT, "fork");
	p = real_fork();
	if (p == 0) {
		uid_perm = 0;
		gid_perm = 0;
	}
	return p;
}

uid_t getuid(void) { return cur_uid; }
uid_t geteuid(void) { return cur_uid; }
gid_t getgid(void) { return cur_gid; }
gid_t getegid(void) { return cur_gid; }