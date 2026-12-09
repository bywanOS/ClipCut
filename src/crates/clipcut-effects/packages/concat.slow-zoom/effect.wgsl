// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Bywan and ClipCut contributors

// Slow Zoom: the picture eases from full frame to a closer crop (or back
// out) over the chosen seconds from the clip's start, then holds. The
// easing is smoothstep, so the move starts and settles gently.

struct Params { direction: f32, amount: f32, duration: f32 }

fn effect(uv: vec2<f32>) -> vec4<f32> {
    let a = clamp(params.amount, 0.0, 100.0) / 100.0;
    let dur = max(params.duration, 0.1);
    let p = clamp(max(frame.clip_time, 0.0) / dur, 0.0, 1.0);
    let e = p * p * (3.0 - 2.0 * p);
    let close = 1.0 + 0.6 * a;
    var z = mix(1.0, close, e);
    if (params.direction > 0.5) {
        z = mix(close, 1.0, e);
    }
    return sample((uv - vec2<f32>(0.5)) / z + vec2<f32>(0.5));
}
