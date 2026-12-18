// Windows stand-in: the benchmark only reads Linux sysfs (absent here), so opendir never succeeds.
#pragma once
struct dirent { char d_name[260]; };
struct DIR;
inline DIR* opendir(const char*) { return nullptr; }
inline dirent* readdir(DIR*) { return nullptr; }
inline int closedir(DIR*) { return 0; }
