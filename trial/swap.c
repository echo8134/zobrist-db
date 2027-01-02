// Trial only: does a name still open the earlier file after another file took its place?
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static char dir[PATH_MAX], name[PATH_MAX], next[PATH_MAX], aside[PATH_MAX];
static atomic_int stop;
static atomic_long opens, missing, twice;

static void *reader(void *unused) {
    (void)unused;
    while (!stop) {
        int file = open(name, O_RDONLY);
        if (file < 0) { if (errno == ENOENT) { missing++; file = open(name, O_RDONLY); if (file < 0) { if (errno == ENOENT) twice++; } else close(file); } }
        else close(file);
        opens++;
    }
    return NULL;
}
static ino_t by_name(void) {
    int file = open(name, O_RDONLY);
    struct stat data;
    if (file < 0) return 0;
    fstat(file, &data);
    close(file);
    return data.st_ino;
}
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static int make(const char *path) {
    int file = open(path, O_RDWR | O_CREAT | O_EXCL, 0644);
    if (file < 0 || write(file, "game", 4) != 4) { perror("make"); exit(2); }
    return file;
}

int main(int count, char **words) {
    const char *mode = words[1];
    int readers = atoi(words[2]);
    double seconds = atof(words[3]);
    snprintf(dir, sizeof dir, "%s/trial-XXXXXX", words[4]);
    if (!mkdtemp(dir)) { perror("mkdtemp"); return 2; }
    snprintf(name, sizeof name, "%s/games", dir);
    char folder[PATH_MAX];
    snprintf(folder, sizeof folder, "%s/own", dir);
    mkdir(folder, 0755);
    snprintf(next, sizeof next, "%s/games", folder);
    snprintf(aside, sizeof aside, "%s/aside", folder);
    close(make(name));
    pthread_t threads[16];
    for (int i = 0; i < readers; i++) pthread_create(&threads[i], NULL, reader, NULL);
    long rounds = 0, stale = 0, later = 0, lasting = 0, own_missing = 0, healed[6] = {0}, kept = 0;
    double end = now() + seconds;
    while (now() < end) {
        rounds++;
        int file = make(next);
        struct stat data;
        fstat(file, &data);
        int failed;
        if (!strncmp(mode, "swap", 4)) failed = renamex_np(next, name, RENAME_SWAP);
        else failed = rename(next, name);
        if (failed) { perror(mode); return 2; }
        if (!strcmp(mode, "swap-aside")) { if (rename(next, aside)) { perror("aside"); return 2; } }
        if (!strcmp(mode, "swap-unlink")) unlink(next);
        if (!strcmp(mode, "swap-back")) { if (rename(next, aside) || rename(aside, next)) { perror("back"); return 2; } }
        ino_t seen = by_name();
        if (!seen) own_missing++;
        else if (seen != data.st_ino) stale++;
        int wrong = 0;
        // A lookup that began before the exchange can still end now.
        for (int i = 0; i < 20; i++) { ino_t now_seen = by_name(); if (now_seen && now_seen != data.st_ino) wrong = 1; else wrong = 0; }
        if (wrong) {
            later++;
            usleep(20000);
            if (by_name() != data.st_ino) {
                lasting++;
                struct stat path;
                // What makes the name right again?
                lstat(name, &path);
                if (path.st_ino == data.st_ino) healed[0]++;
                else {
                    int folder_file = open(dir, O_RDONLY); fsync(folder_file); close(folder_file);
                    if (by_name() == data.st_ino) healed[1]++;
                    else {
                        chmod(name, 0644);
                        if (by_name() == data.st_ino) healed[2]++;
                        else {
                            if (!strcmp(mode, "swap") || !strcmp(mode, "swap-back")) rename(next, aside);
                            if (by_name() == data.st_ino) healed[3]++;
                            else { unlink(next); unlink(aside); if (by_name() == data.st_ino) healed[4]++; else kept++; }
                        }
                    }
                }
            }
        }
        unlink(next); unlink(aside);
        close(file);
    }
    stop = 1;
    for (int i = 0; i < readers; i++) pthread_join(threads[i], NULL);
    struct statfs drive; statfs(dir, &drive);
    printf("%-11s readers %d %s: rounds %ld, old file at once %ld, after 20 tries %ld, after 20 ms %ld (right after lstat %ld, folder sync %ld, chmod %ld, old renamed %ld, old removed %ld, never %ld), name missing for writer %ld, for readers %ld of %ld, also at a second look %ld\n",
        mode, readers, drive.f_fstypename, rounds, stale, later, lasting, healed[0], healed[1], healed[2], healed[3], healed[4], kept, own_missing, (long)missing, (long)opens, (long)twice);
    unlink(name); rmdir(folder); rmdir(dir);
    return 0;
}
