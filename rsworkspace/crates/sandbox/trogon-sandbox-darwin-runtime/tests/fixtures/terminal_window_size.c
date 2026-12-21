#include <stdio.h>
#include <sys/ioctl.h>
#include <unistd.h>

int main(void) {
    struct winsize dimensions = {0};
    if (ioctl(STDIN_FILENO, TIOCGWINSZ, &dimensions) != 0) {
        fputs("terminal dimensions unavailable\n", stderr);
        return 2;
    }
    if (dimensions.ws_row == 0 || dimensions.ws_col == 0) {
        fputs("terminal dimensions are empty\n", stderr);
        return 3;
    }
    printf("%hu %hu\n", dimensions.ws_row, dimensions.ws_col);
    return 0;
}
