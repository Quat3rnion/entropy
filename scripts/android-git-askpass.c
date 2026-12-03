/* Git invokes this executable directly for an HTTPS credential prompt. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv)
{
    const char *value;
    if (argc != 2)
        return 1;
    if (!strncmp(argv[1], "Username for 'https://", 22))
        value = getenv("ENTROPY_GIT_USER");
    else if (!strncmp(argv[1], "Password for 'https://", 22))
        value = getenv("ENTROPY_GIT_TOKEN");
    else
        return 1;
    if (!value || !*value || strpbrk(value, "\r\n"))
        return 1;
    return puts(value) < 0;
}
