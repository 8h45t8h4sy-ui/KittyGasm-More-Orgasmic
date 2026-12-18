@echo off
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
cd /d %~dp0
cl /nologo /std:c++17 /O2 /EHsc /W3 /Fe:kgnr_bench.exe kgnr_bench.cpp > bench-build.log 2>&1
echo rc=%errorlevel%
