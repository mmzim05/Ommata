# 3. Link a minimal FFmpeg statically

Status: accepted

Distro FFmpeg differs between machines and can fail to build against (bindgen with
CUDA headers). `scripts/build-ffmpeg.sh` builds a minimal FFmpeg and dav1d from pinned,
checksummed sources into `target/ffmpeg`, and the binary links them statically. libva,
zlib and the x264, x265 and SVT-AV1 libraries stay dynamic, because libva loads the GPU
driver at runtime. The build is GPL because of x264 and x265.

Consequences: one reproducible binary, and a slow first build. CI caches the build.
