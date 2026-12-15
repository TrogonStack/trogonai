#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static int write_all(int fd, const void *buffer, size_t length) {
    const char *bytes = buffer;
    size_t sent = 0;
    while (sent < length) {
        ssize_t count = write(fd, bytes + sent, length - sent);
        if (count < 0) {
            if (errno == EINTR) {
                continue;
            }
            return 1;
        }
        sent += (size_t)count;
    }
    return 0;
}

static int copy_fd(int fd) {
    char buffer[4096];
    for (;;) {
        ssize_t count = read(fd, buffer, sizeof(buffer));
        if (count < 0) {
            if (errno == EINTR) {
                continue;
            }
            return 1;
        }
        if (count == 0) {
            return 0;
        }
        if (write_all(STDOUT_FILENO, buffer, (size_t)count) != 0) {
            return 1;
        }
    }
}

static int run_echo(int argc, char **argv) {
    for (int index = 2; index < argc; ++index) {
        if (index > 2 && write_all(STDOUT_FILENO, " ", 1) != 0) {
            return 1;
        }
        size_t length = strlen(argv[index]);
        if (write_all(STDOUT_FILENO, argv[index], length) != 0) {
            return 1;
        }
    }
    return write_all(STDOUT_FILENO, "\n", 1);
}

static int run_false(void) {
    return 1;
}

static int run_pwd(void) {
    char cwd[1024];
    if (getcwd(cwd, sizeof(cwd)) == NULL) {
        return 1;
    }
    size_t length = strlen(cwd);
    if (write_all(STDOUT_FILENO, cwd, length) != 0) {
        return 1;
    }
    return write_all(STDOUT_FILENO, "\n", 1);
}

static int run_printenv(int argc, char **argv) {
    if (argc != 3) {
        return 1;
    }
    const char *value = getenv(argv[2]);
    if (value == NULL) {
        return 1;
    }
    size_t length = strlen(value);
    if (write_all(STDOUT_FILENO, value, length) != 0) {
        return 1;
    }
    return write_all(STDOUT_FILENO, "\n", 1);
}

static int run_cat(int argc, char **argv) {
    if (argc == 2) {
        return copy_fd(STDIN_FILENO);
    }
    if (argc != 3) {
        return 1;
    }
    int fd = open(argv[2], O_RDONLY);
    if (fd < 0) {
        return 1;
    }
    int status = copy_fd(fd);
    if (close(fd) != 0) {
        return 1;
    }
    return status;
}

static int run_sleep(int argc, char **argv) {
    if (argc != 3) {
        return 1;
    }
    char *end = NULL;
    errno = 0;
    unsigned long seconds = strtoul(argv[2], &end, 10);
    if (errno != 0 || end == argv[2] || *end != '\0' || seconds == 0) {
        return 1;
    }
    struct timespec remaining = {.tv_sec = (time_t)seconds, .tv_nsec = 0};
    while (nanosleep(&remaining, &remaining) != 0) {
        if (errno != EINTR) {
            return 1;
        }
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        return 1;
    }
    if (strcmp(argv[1], "echo") == 0) {
        return run_echo(argc, argv);
    }
    if (strcmp(argv[1], "false") == 0) {
        return run_false();
    }
    if (strcmp(argv[1], "pwd") == 0) {
        return run_pwd();
    }
    if (strcmp(argv[1], "printenv") == 0) {
        return run_printenv(argc, argv);
    }
    if (strcmp(argv[1], "cat") == 0) {
        return run_cat(argc, argv);
    }
    if (strcmp(argv[1], "sleep") == 0) {
        return run_sleep(argc, argv);
    }
    return 127;
}
