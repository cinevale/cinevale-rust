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
- `testsrc-4s.ts`: `testsrc-4s.mp4` in MPEG-TS (`ffmpeg -i testsrc-4s.mp4 -c copy -f mpegts testsrc-4s.ts`), for a link that
  plays as live.
- `tracks-4s.mkv`: the same pattern with two tones (440 Hz `eng` "Tone", 880 Hz `fre` "High tone") and an embedded
  SRT track (`eng` "Embedded", "Embedded line" for 0–3.9 s), for the track lists:

  ```sh
  printf '1\n00:00:00,000 --> 00:00:03,900\nEmbedded line\n' > embedded.srt
  ffmpeg -f lavfi -i "testsrc2=size=320x180:rate=25:duration=4" \
    -f lavfi -i "sine=frequency=440:duration=4:sample_rate=48000" \
    -f lavfi -i "sine=frequency=880:duration=4:sample_rate=48000" -i embedded.srt \
    -map 0 -map 1 -map 2 -map 3 -c:v libx264 -preset veryslow -crf 30 -pix_fmt yuv420p -g 25 \
    -c:a aac -b:a 32k -ac 1 -c:s srt -shortest -map_metadata -1 \
    -metadata:s:a:0 language=eng -metadata:s:a:0 title="Tone" \
    -metadata:s:a:1 language=fre -metadata:s:a:1 title="High tone" \
    -metadata:s:s:0 language=eng -metadata:s:s:0 title="Embedded" tracks-4s.mkv
  ```
- `chapters-4s.mkv`: `testsrc-4s.mp4` with two chapters, "First" (0–2 s) and "Second" (2–4 s), for the Chapter menu:

  ```sh
  printf ';FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=First\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\ntitle=Second\n' > chapters.txt
  ffmpeg -i testsrc-4s.mp4 -i chapters.txt -map 0 -map_metadata 1 -map_chapters 1 -c copy chapters-4s.mkv
  ```
- `two-video-4s.mkv`: two video streams (the pattern at 320×180, SMPTE bars at 160×90) and the tone, for Video ▸ Video
  Track:

  ```sh
  ffmpeg -f lavfi -i "testsrc2=size=320x180:rate=25:duration=4" -f lavfi -i "smptebars=size=160x90:rate=25:duration=4" \
    -f lavfi -i "sine=frequency=440:duration=4:sample_rate=48000" -map 0 -map 1 -map 2 \
    -c:v libx264 -preset veryslow -crf 30 -pix_fmt yuv420p -g 25 -c:a aac -b:a 32k -ac 1 -shortest -map_metadata -1 \
    two-video-4s.mkv
  ```
- `interlaced-4s.mkv`: the pattern at 50 fps woven into 25 interlaced frames (top field first), with the tone, for
  Video ▸ Deinterlace:

  ```sh
  ffmpeg -f lavfi -i "testsrc2=size=320x240:rate=50:duration=4" -f lavfi -i "sine=frequency=440:duration=4:sample_rate=48000" \
    -vf "tinterlace=mode=interleave_top,setfield=tff" -c:v libx264 -preset veryslow -crf 30 -flags +ildct+ilme \
    -x264-params tff=1 -pix_fmt yuv420p -c:a aac -b:a 32k -ac 1 -shortest -map_metadata -1 interlaced-4s.mkv
  ```
- `hls-two.m3u8` with `hls-two-0.m3u8`, `hls-two-1.m3u8` and their `hls-two-*-*.ts` segments: an adaptive stream with
  two qualities (the pattern at 320×180 and 160×90, each with the tone, 2 s segments), for the quality list:

  ```sh
  ffmpeg -f lavfi -i "testsrc2=size=320x180:rate=25:duration=4" -f lavfi -i "sine=frequency=440:duration=4:sample_rate=48000" \
    -filter_complex "[0:v]split=2[a][b];[b]scale=160:90[small]" -map "[a]" -map "[small]" -map 1:a -map 1:a \
    -c:v libx264 -preset veryslow -crf 30 -pix_fmt yuv420p -g 25 -sc_threshold 0 -b:v:0 300k -b:v:1 100k \
    -c:a aac -b:a 32k -ac 1 -map_metadata -1 -f hls -hls_time 2 -hls_playlist_type vod -master_pl_name hls-two.m3u8 \
    -var_stream_map "v:0,a:0 v:1,a:1" -hls_segment_filename "hls-two-%v-%d.ts" "hls-two-%v.m3u8"
  ```
- `a-line.srt`: one line, "A line from a file", for loading subtitles from a file.
- `not-subtitles.srt`: text and a few binary bytes with a subtitle file's name, for the "couldn't read" path.

The reference clips (1080p and 4K Big Buck Bunny, CC BY 3.0) come from gpui-video's `scripts/fetch-media.sh` into
`$CINEVALE_MEDIA`; the tests that use them say so when it isn't set.
