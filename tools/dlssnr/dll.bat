@echo off
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
cd /d %~dp0obj
cl /nologo /c /std:c++17 /O2 /EHsc /utf-8 /W0 /MD /DNDEBUG /DNOMINMAX /D_CRT_SECURE_NO_WARNINGS /DNR_BUILD_STAMP="\"kg2\"" /I"%~dp0compat" /FI"%~dp0compat\msvc_first.h" /I"%SRC%\toolchain\Vulkan-Headers\include" /I"%SRC%\windows\src" /I"%SRC%\windows\src\core" /I"%SRC%\windows\src\pe" "%~dp0kgnr.cpp" > kgnr.log 2>&1
echo compile rc=%errorlevel%
link /nologo /DLL /DELAYLOAD:vulkan-1.dll /OUT:..\kgnr.dll kgnr.obj nr_runtime.obj nr_native_plan.obj nr_renodx.obj nr_pe_log.obj nr_pe_crash.obj nr_pe_interop.obj nr_pe_session.obj nr_pe_bridge.obj nr_pe_d3d12split.obj nr_pe_config.obj nr_screenshot.obj ..\vulkan-1.lib d3d12.lib dxgi.lib d3d11.lib d3d10.lib user32.lib ole32.lib advapi32.lib shell32.lib windowscodecs.lib delayimp.lib > link.log 2>&1
echo link rc=%errorlevel%
