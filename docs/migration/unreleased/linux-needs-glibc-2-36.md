# Lumen on Linux needs glibc 2.36 or newer

The Linux toolchain, the engine and every app `lumenc package` builds now
need glibc 2.36 or newer at run time: Debian 12, Ubuntu 24.04, Fedora 37, or
a newer release. Ubuntu 22.04 (glibc 2.35) and RHEL 9 (glibc 2.34) are below
the floor: a packaged app or `lumenc` itself fails to start there with a
loader error about a missing glibc version.

This affects you if you develop on, or ship an app to, an older
distribution. Move those machines to a supported release. An app you
packaged with an earlier toolchain keeps the floor it was built with until
you package it again.
