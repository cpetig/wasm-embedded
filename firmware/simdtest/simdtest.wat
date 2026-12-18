;; SIMD self-test and benchmark for the native arm32 engine: the same kernel
;; with v128 (i8x16.add, i16x8.sub, unaligned v128.load/store) and with
;; scalar loads and stores. Buffers: A at 0, B at 1024+1 (unaligned), C at
;; 4096 (vector result), D at 8192 (scalar result), 1024 bytes each.
(module
  (memory (export "mem") 1)

  (func (export "vec") (param $reps i32)
    (local $i i32) (local $c v128)
    (loop $r
      (local.set $i (i32.const 0))
      (loop $l
        (local.set $c (i8x16.add (v128.load (local.get $i))
                                 (v128.load offset=1025 (local.get $i))))
        (v128.store offset=4096 (local.get $i)
          (i16x8.sub (local.get $c) (v128.load (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 16)))
        (br_if $l (i32.lt_u (local.get $i) (i32.const 1024))))
      (local.set $reps (i32.sub (local.get $reps) (i32.const 1)))
      (br_if $r (local.get $reps))))

  ;; The same with scalar code: bytewise add, then 16-bit subtract.
  (func (export "scalar") (param $reps i32)
    (local $i i32)
    (loop $r
      (local.set $i (i32.const 0))
      (loop $l
        (i32.store8 offset=8192 (local.get $i)
          (i32.add (i32.load8_u (local.get $i)) (i32.load8_u offset=1025 (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $l (i32.lt_u (local.get $i) (i32.const 1024))))
      (local.set $i (i32.const 0))
      (loop $l
        (i32.store16 offset=8192 (local.get $i)
          (i32.sub (i32.load16_u offset=8192 (local.get $i)) (i32.load16_u (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 2)))
        (br_if $l (i32.lt_u (local.get $i) (i32.const 1024))))
      (local.set $reps (i32.sub (local.get $reps) (i32.const 1)))
      (br_if $r (local.get $reps))))

  ;; v128 across calls, as parameters and results, and in a global.
  (global $g (mut v128) (v128.const i32x4 0 0 0 0))
  (func $mix (param v128 v128) (result v128)
    (i16x8.add (i8x16.sub (local.get 0) (local.get 1)) (global.get $g)))
  (func (export "calls") (param $n i32) (result i32)
    (local $v v128)
    (local.set $v (v128.const i8x16 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16))
    (loop $l
      (global.set $g (i8x16.add (global.get $g) (v128.const i8x16 3 3 3 3 3 3 3 3 3 3 3 3 3 3 3 3)))
      (local.set $v (call $mix (local.get $v) (v128.const i16x8 1 -1 2 -2 3 -3 4 -4)))
      (local.set $n (i32.sub (local.get $n) (i32.const 1)))
      (br_if $l (local.get $n)))
    (v128.store offset=12288 (i32.const 0) (local.get $v))
    (i32.load offset=12288 (i32.const 0)))
  ;; Lane access and splat on every lane type, folded into one i32.
  (func (export "lanes") (param $x i32) (result i32)
    (local $v v128) (local $w v128) (local $s i32)
    (local.set $v (i8x16.splat (local.get $x)))
    (local.set $v (i8x16.replace_lane 5 (local.get $v) (i32.const 0x81)))
    (local.set $v (i16x8.replace_lane 7 (local.get $v) (i32.add (local.get $x) (i32.const 0x1234))))
    (local.set $v (i32x4.replace_lane 1 (local.get $v) (i32.mul (local.get $x) (i32.const 3))))
    (local.set $v (i32x4.add (local.get $v) (i32x4.splat (i32.const 0x01000001))))
    (local.set $v (i16x8.add (local.get $v) (i16x8.splat (local.get $x))))
    (local.set $s (i8x16.extract_lane_s 5 (local.get $v)))
    (local.set $s (i32.add (local.get $s) (i8x16.extract_lane_u 15 (local.get $v))))
    (local.set $s (i32.add (local.get $s) (i16x8.extract_lane_s 7 (local.get $v))))
    (local.set $s (i32.add (local.get $s) (i16x8.extract_lane_u 2 (local.get $v))))
    (local.set $s (i32.add (local.get $s) (i32x4.extract_lane 1 (local.get $v))))
    (local.set $s (i32.add (local.get $s) (i32.wrap_i64 (i64x2.extract_lane 1 (local.get $v)))))
    ;; Float lanes: the value goes in and comes out unchanged.
    (local.set $v (f32x4.replace_lane 3 (local.get $v) (f32.convert_i32_s (local.get $x))))
    (local.set $s (i32.add (local.get $s) (i32.trunc_f32_s (f32x4.extract_lane 3 (local.get $v)))))
    (local.set $w (f64x2.splat (f64.convert_i32_s (local.get $x))))
    (local.set $w (f64x2.replace_lane 0 (local.get $w) (f64.const 0.5)))
    (local.set $s (i32.add (local.get $s) (i32.trunc_f64_s (f64x2.extract_lane 1 (local.get $w)))))
    (local.set $w (f32x4.splat (f32.const 2.0)))
    (local.set $s (i32.add (local.get $s) (i32.trunc_f32_s (f32x4.extract_lane 2 (local.get $w)))))
    (local.set $w (i64x2.splat (i64.extend_i32_u (local.get $x))))
    (local.set $w (i64x2.replace_lane 1 (local.get $w) (i64.const 0x100000007)))
    (local.set $s (i32.add (local.get $s) (i32.wrap_i64 (i64x2.extract_lane 0 (local.get $w)))))
    (local.set $s (i32.add (local.get $s) (i32.wrap_i64 (i64.shr_u (i64x2.extract_lane 1 (local.get $w)) (i64.const 32)))))
    (local.get $s))
  ;; Byte permutations: each shuffle strategy and swizzle, on two vectors and
  ;; an index vector read from memory at 16384 (x), 16400 (y), 16416 (idx);
  ;; the results go to 16432 + 16 * k.
  (func (export "perm")
    (local $x v128) (local $y v128)
    (local.set $x (v128.load (i32.const 16384)))
    (local.set $y (v128.load (i32.const 16400)))
    (v128.store (i32.const 16432)
      (i8x16.shuffle 24 25 26 27 28 29 30 31 0 1 2 3 4 5 6 7 (local.get $x) (local.get $y)))
    (v128.store (i32.const 16448)
      (i8x16.shuffle 12 13 14 15 20 21 22 23 4 5 6 7 4 5 6 7 (local.get $x) (local.get $y)))
    (v128.store (i32.const 16464)
      (i8x16.shuffle 16 17 18 19 20 21 22 23 28 29 30 31 0 1 2 3 (local.get $x) (local.get $y)))
    (v128.store (i32.const 16480)
      (i8x16.shuffle 31 0 30 1 29 2 28 3 5 5 5 5 16 8 24 15 (local.get $x) (local.get $y)))
    (v128.store (i32.const 16496)
      (i8x16.swizzle (local.get $x) (v128.load (i32.const 16416)))))
)
