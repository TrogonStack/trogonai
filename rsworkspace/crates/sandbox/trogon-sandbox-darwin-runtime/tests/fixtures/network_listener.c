#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    const int port = atoi(argv[2]);
    struct sockaddr_in address = {.sin_len = sizeof(address), .sin_family = AF_INET};
    if (port < 1 || port > 65535 || inet_pton(AF_INET, argv[1], &address.sin_addr) != 1) return 2;
    address.sin_port = htons((unsigned short)port);
    int server = socket(AF_INET, SOCK_STREAM, 0);
    if (server < 0 || bind(server, (struct sockaddr *)&address, sizeof(address)) != 0 || listen(server, 8) != 0) {
        perror("listener");
        return 1;
    }
    signal(SIGPIPE, SIG_IGN);
    printf("ready\n");
    fflush(stdout);
    char reply[256];
    const int length = snprintf(reply, sizeof(reply), "HTTP/1.0 200 OK\r\nContent-Length: %zu\r\n\r\n%s", strlen(argv[3]), argv[3]);
    if (length < 0 || (size_t)length >= sizeof(reply)) return 2;
    for (;;) {
        int client = accept(server, NULL, NULL);
        if (client < 0) {
            if (errno == EINTR) continue;
            perror("accept");
            return 1;
        }
        char request[4096];
        struct timeval timeout = {.tv_sec = 3};
        setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
        if (recv(client, request, sizeof(request), 0) > 0) {
            size_t sent = 0;
            while (sent < (size_t)length) {
                ssize_t count = send(client, reply + sent, (size_t)length - sent, 0);
                if (count <= 0) break;
                sent += (size_t)count;
            }
        }
        close(client);
    }
}
