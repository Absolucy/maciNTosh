0 value ofs-screen
0 value ofs-width
0 value ofs-height
0 value ofs-scale
0 value ofs-x
0 value ofs-y
0 value ofs-w
0 value ofs-h
0 value ofs-ink
0 value ofs-paper
0 value ofs-dst
d# 2048 buffer: ofs-tile

: ofs-display-prop
  ofs-screen ihandle>phandle get-package-property if 0 exit then
  dup d# 4 < if 2drop 0 exit then
  decode-int -rot 2drop
;
: ofs-method?
  ofs-screen ihandle>phandle find-method if drop true else false then
;
: ofs-close
  ofs-screen if ofs-screen close-dev then
  0 to ofs-screen 0 to ofs-width 0 to ofs-height
;
: ofs-open
  ofs-screen if true exit then
  " screen" ['] open-dev catch if 2drop false exit then
  dup 0= if exit then to ofs-screen
  " fill-rectangle" ofs-method? " draw-rectangle" ofs-method? and
  " color!" ofs-method? and 0= if ofs-close false exit then
  erase-screen
  " width" ofs-display-prop to ofs-width
  " height" ofs-display-prop to ofs-height
  " depth" ofs-display-prop d# 8 =
  ofs-width 0> and ofs-height 0> and
  char-width 0> and char-width d# 8 <= and
  char-height 0> and char-height d# 16 <= and
  fontbytes 1 = and dup 0= if ofs-close then
;
: ofs-color
  ofs-screen 0= if 2drop 2drop exit then
  d# 3 roll d# 255 and " color!" ofs-screen $call-method
;
: ofs-fits?
  ofs-x 0>= ofs-y 0>= and ofs-w 0> and ofs-h 0> and
  ofs-x ofs-width ofs-w - <= and ofs-y ofs-height ofs-h - <= and
;
: ofs-rect
  to ofs-ink to ofs-h to ofs-w to ofs-y to ofs-x
  ofs-fits? if
    ofs-ink ofs-x ofs-y ofs-w ofs-h
    " fill-rectangle" ofs-screen $call-method
  then
;
: ofs-pixel
  ofs-dst ofs-scale rot fill
  ofs-dst ofs-scale + to ofs-dst
;
: ofs-replicate
  ofs-scale 1 ?do
    ofs-dst ofs-w - ofs-dst ofs-w move
    ofs-dst ofs-w + to ofs-dst
  loop
;
: ofs-draw
  ofs-tile ofs-x ofs-y ofs-w ofs-h " draw-rectangle" ofs-screen $call-method
;
: ofs-char
  >font ofs-tile to ofs-dst
  char-height 0 do
    dup c@ char-width 0 do
      dup h# 80 and if ofs-ink else ofs-paper then ofs-pixel 2*
    loop drop
    ofs-replicate 1+
  loop drop ofs-draw
;
: ofs-label
  to ofs-paper to ofs-ink d# 1 max d# 4 min to ofs-scale
  to ofs-y to ofs-x
  char-width ofs-scale * to ofs-w char-height ofs-scale * to ofs-h
  bounds ?do
    ofs-fits? if i c@ ofs-char then
    ofs-x ofs-w + to ofs-x
  loop
;
: ofs-bitmap
  d# 1 max d# 4 min to ofs-scale
  to ofs-w to ofs-y to ofs-x
  ofs-w 0<= ofs-w d# 128 > or if 2drop exit then
  ofs-w / ofs-w ofs-scale * to ofs-w ofs-scale to ofs-h
  0 ?do
    ofs-fits? if
      ofs-tile to ofs-dst
      dup ofs-w ofs-scale / bounds ?do i c@ ofs-pixel loop
      ofs-replicate ofs-draw
    then
    ofs-w ofs-scale / + ofs-y ofs-h + to ofs-y
  loop drop
;
