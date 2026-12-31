# Test media

Made here, for the end-to-end tests; no third-party material (CC0, like the test code).

- `testsrc-4s.mp4`: 4 s of FFmpeg's `testsrc2` pattern, 320×180 at 25 fps, H.264, with a 440 Hz tone (AAC, mono,
  tagged `eng`, titled "Tone"):

  ```sh
  ffmpeg -f lavfi -i "testsrc2=size=320x180:rate=25:duration=4" \
    -f lavfi -i "sine=frequency=440:duration=4:sample_rate=48000" \
    -c:v libx264 -preset veryslow -crf 30 -pix_fmt yuv420p -g 25 -c:a aac -b:a 32k -ac 1 -shortest \
    -map_metadata -1 -metadata:s:a:0 language=eng -metadata:s:a:0 title="Tone" testsrc-4s.mp4
  ```
- `not-a-video.mp4`: text with a video's name, for the "can't play this" path.

The reference clips (1080p and 4K Big Buck Bunny, CC BY 3.0) come from gpui-video's `scripts/fetch-media.sh` into
`$CINEVALE_MEDIA`; the tests that use them say so when it isn't set.
