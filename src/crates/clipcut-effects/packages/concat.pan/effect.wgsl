// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Bywan and ClipCut contributors

// Pan: the frame is enlarged just enough to hide the travel, and the
// view glides from one side to the other over the chosen seconds from
// the clip's start, eased with smoothstep, then holds.

struct Params { direction: f32, amount: f32, duration: f32 }

fn effect(uv: vec2<f32>) -> vec4<f32> {
    let a = clamp(params.amount, 0.0, 100.0) / 100.0;
    let dur = max(params.duration, 0.1);
    let p = clamp(max(frame.clip_time, 0.0) / dur, 0.0, 1.0);
    let e = p * p * (3.0 - 2.0 * p);
    // Travel in frame units; the zoom below covers exactly this much.
    let travel = 0.25 * a;
    let z = 1.0 + 2.0 * travel;
    var dir = vec2<f32>(1.0, 0.0);
    if (params.direction < 0.5) {
        dir = vec2<f32>(-1.0, 0.0);
    } else if (params.direction < 1.5) {
        dir = vec2<f32>(1.0, 0.0);
    } else if (params.direction < 2.5) {
        dir = vec2<f32>(0.0, -1.0);
    } else {
        dir = vec2<f32>(0.0, 1.0);
    }
    // Aspect-correct: a frame-height of travel vertically is a smaller
    // fraction of the width horizontally.
    let aspect = frame.size.x / max(frame.size.y, 1.0);
    let step = dir * vec2<f32>(travel / max(aspect, 0.01), travel);
    let centre = vec2<f32>(0.5) + step * (e - 0.5) * 2.0 * 0.5;
    return sample((uv - vec2<f32>(0.5)) / z + centre);
}
