Small clips with a test picture and a tone, made with FFmpeg's `testsrc2` and
`sine` sources. They last 2 seconds, have 25 pictures per second and a key frame
at each full second. `animation_pcm.mov` holds what the player has no
tracer for yet. `mpeg4_avi.mkv` was an AVI file before, so its times
are in the order of the packets. Those that start
with `raw` are uncompressed.
