@echo off
setlocal
for /f "delims=" %%S in ('rustc --print sysroot') do set "RUST_SYSROOT=%%S"
"%RUST_SYSROOT%\lib\rustlib\x86_64-pc-windows-msvc\bin\gcc-ld\lld-link.exe" %*
exit /b %ERRORLEVEL%
