@echo off
setlocal enabledelayedexpansion
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
cd /d %~dp0obj
set D=/DNR_GEMM_WIDE_MT=64 /DNR_GEMM_WIDE_NT=256 /DNR_GEMM_PROJ_MT=32 /DNR_GEMM_PROJ_NT=128 /DNR_PROJW_MIN_TOKENS=768 /DNR_GEMM_REMAP_HOST=1 /DNR_FFWD_WGW=4 /DNR_FFWD_GMAJOR=1 /DNR_UPSVIEW_VEC=1 /DNR_REPACK_VEC=1 /DNR_WIDE_UPS_MASK=7 /DNR_PERSIST_DF=1 /DNR_DS_FUSE=15 /DNR_DECUPS_VEC=16 /DNR_DECQ_SMALL=1 /DNR_PERSIST_DS_MASK=7 /DNR_PERSIST_UPS_MASK=7 /DNR_REPACK_FOLD=1 /DNR_STRAG_PCT=25 /DNR_PERSIST_ONE_MASK=6 /DNR_NOISE_FIELD=1 /DNR_FFWD_FM2_MIN_TOKENS=2560 /DNR_POST_ALPHA=1 /DNR_TCHAIN_TILES=1
set F=/nologo /c /std:c++17 /O2 /EHsc /bigobj /utf-8 /W0 /MD /DNDEBUG /DNOMINMAX /D_CRT_SECURE_NO_WARNINGS /DNR_BUILD_STAMP="\"kg2\"" /I"%~dp0compat" /FI"%~dp0compat\msvc_first.h" /I"%SRC%\toolchain\Vulkan-Headers\include" /I"%SRC%\windows\src" /I"%SRC%\windows\src\core" /I"%SRC%\windows\src\pe" /I"%SRC%\artifacts\ref\minhook\include"
for %%f in (%FILES%) do (
  cl %F% %D% "%SRC%\windows\src\%%f" > "%%~nf.log" 2>&1
  echo %%f rc=!errorlevel!
)
