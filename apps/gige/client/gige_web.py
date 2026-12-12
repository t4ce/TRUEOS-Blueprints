#!/usr/bin/env python3
"""GuitarraGears (GiGe) — Gen 2 Pattern Synth with Web Audio drums + 1 synth voice."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import socket
import sys
import time

DEFAULT_ESP_IP = "192.168.178.118"
DEFAULT_ESP_PORT = 4242
DEFAULT_ZERO_DEG = 134.0
DEFAULT_SWING_DEG = 20.0
DEFAULT_DAMP_DEG = 9.0

HTML_PAGE = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>GuitarraGears (GiGe) — Pattern Synth</title>
<style>
  :root {
    --bg: #0e1015;
    --card: #161922;
    --cell: #1d2230;
    --border: #282f40;
    --text: #edf1f7;
    --muted: #8b95a8;
    --L: #38bdf8;
    --R: #f59e0b;
    --LR: #a855f7;
    --DL: #10b981;
    --DR: #34d399;
    --kick: #f43f5e;
    --snare: #fb923c;
    --hat: #eab308;
    --voice: #22d3ee;
    --accent: #3b82f6;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0;
    padding: 18px;
    background: var(--bg);
    color: var(--text);
    font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, Roboto, sans-serif;
    display: flex;
    justify-content: center;
  }
  .wrap { width: 100%; max-width: 960px; display: grid; gap: 12px; }
  .card {
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 14px 16px;
  }
  .topbar {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    align-items: end;
    justify-content: space-between;
  }
  .brand { display: flex; align-items: center; gap: 10px; }
  .brand h1 { margin: 0; font-size: 17px; font-weight: 750; letter-spacing: -.01em; }
  .park-badge {
    font-family: ui-monospace, Menlo, monospace;
    font-size: 12px;
    font-weight: 700;
    padding: 4px 9px;
    border-radius: 999px;
    background: #10131b;
    border: 1px solid var(--border);
    color: var(--text);
  }
  .cfg-fields { display: flex; flex-wrap: wrap; gap: 8px; align-items: end; }
  .field label {
    display: block;
    font-size: 10px;
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: .05em;
    margin-bottom: 3px;
  }
  .field input, select {
    background: #0d0f14;
    border: 1px solid var(--border);
    color: var(--text);
    border-radius: 7px;
    padding: 6px 8px;
    font-size: 13px;
    font-family: ui-monospace, Menlo, monospace;
  }
  .w-ip { width: 138px; }
  .w-sm { width: 66px; }
  button {
    border: 1px solid var(--border);
    background: #212736;
    color: var(--text);
    border-radius: 8px;
    padding: 7px 11px;
    font-size: 12px;
    font-weight: 650;
    cursor: pointer;
    transition: filter .1s, transform .05s;
  }
  button:hover { filter: brightness(1.12); }
  button:active { transform: translateY(1px); }
  .btn-blue { background: var(--accent); border-color: var(--accent); color: #fff; }
  .btn-green { background: #10b981; border-color: #10b981; color: #051b13; }
  .btn-red { background: #ef4444; border-color: #ef4444; color: #fff; }
  .btn-muted { background: #12151d; color: var(--muted); border-color: #232938; }

  /* Live Play Pads */
  .pads-head {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    margin-bottom: 10px;
  }
  .section-title { font-size: 12px; font-weight: 700; color: var(--muted); text-transform: uppercase; letter-spacing: .06em; }
  .vel-box { display: flex; align-items: center; gap: 8px; font-size: 12px; font-family: ui-monospace, Menlo, monospace; }
  .vel-box input { width: 130px; accent-color: var(--accent); }
  .pads { display: grid; grid-template-columns: repeat(5, 1fr); gap: 8px; }
  .pad {
    padding: 12px 8px;
    border-radius: 10px;
    background: var(--cell);
    border: 1px solid var(--border);
    text-align: center;
    display: grid;
    gap: 3px;
  }
  .pad .k { font-size: 10px; color: var(--muted); font-family: ui-monospace, Menlo, monospace; }
  .pad .lbl { font-size: 14px; font-weight: 750; }
  .pad.p-L { border-bottom: 3px solid var(--L); }
  .pad.p-R { border-bottom: 3px solid var(--R); }
  .pad.p-LR { border-bottom: 3px solid var(--LR); }
  .pad.p-DL { border-bottom: 3px solid var(--DL); }
  .pad.p-DR { border-bottom: 3px solid var(--DR); }
  .pad.flash { filter: brightness(1.45); }

  /* Sequencer */
  .seq-controls {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    margin-bottom: 10px;
  }
  .seq-left, .seq-right { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .bpm-box { display: flex; align-items: center; gap: 6px; font-size: 12px; font-family: ui-monospace, Menlo, monospace; }
  .bpm-box input { width: 105px; accent-color: var(--accent); }
  .brush-bar { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; margin-bottom: 10px; }
  .brush-btn.active { outline: 2px solid #fff; outline-offset: -2px; }

  .lane-row {
    display: grid;
    grid-template-columns: 74px 1fr;
    gap: 8px;
    align-items: center;
    margin-bottom: 6px;
  }
  .lane-lbl {
    font-size: 11px;
    font-weight: 750;
    font-family: ui-monospace, Menlo, monospace;
    color: var(--muted);
    letter-spacing: .04em;
    text-align: right;
    padding-right: 4px;
  }
  .grid16 { display: grid; grid-template-columns: repeat(16, 1fr); gap: 5px; }
  @media (max-width: 760px) {
    .lane-row { grid-template-columns: 1fr; }
    .lane-lbl { text-align: left; }
    .grid16 { grid-template-columns: repeat(8, 1fr); }
  }
  .step {
    background: var(--cell);
    border: 1px solid var(--border);
    border-radius: 8px;
    height: 58px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 2px;
    cursor: pointer;
    user-select: none;
  }
  .step.beat-start, .drum-cell.beat-start, .voice-cell.beat-start { border-left: 2px solid #4c5875; }
  .step.playing, .drum-cell.playing, .voice-cell.playing { box-shadow: 0 0 0 2px #fff inset; }
  .step .num { font-size: 9px; color: var(--muted); font-family: ui-monospace, Menlo, monospace; }
  .step .tok { font-size: 13px; font-weight: 800; font-family: ui-monospace, Menlo, monospace; }
  .step .vel-dot { font-size: 9px; color: var(--muted); }
  .step[data-t="L"] { background: rgba(56, 189, 248, 0.16); border-color: rgba(56, 189, 248, 0.55); color: var(--L); }
  .step[data-t="R"] { background: rgba(245, 158, 11, 0.16); border-color: rgba(245, 158, 11, 0.55); color: var(--R); }
  .step[data-t="LR"] { background: rgba(168, 85, 247, 0.20); border-color: rgba(168, 85, 247, 0.6); color: #d8b4fe; }
  .step[data-t="DL"] { background: rgba(16, 185, 129, 0.16); border-color: rgba(16, 185, 129, 0.55); color: var(--DL); }
  .step[data-t="DR"] { background: rgba(52, 211, 153, 0.16); border-color: rgba(52, 211, 153, 0.55); color: var(--DR); }

  .divider { border-top: 1px solid var(--border); margin: 10px 0; }
  .drum-cell, .voice-cell {
    background: var(--cell);
    border: 1px solid var(--border);
    border-radius: 6px;
    height: 30px;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    user-select: none;
    font-family: ui-monospace, Menlo, monospace;
    font-size: 11px;
    font-weight: 700;
    color: var(--muted);
  }
  .drum-cell.on-kick  { background: rgba(244, 63, 94, 0.28); border-color: rgba(244, 63, 94, 0.75); color: #fda4af; }
  .drum-cell.on-snare { background: rgba(251, 146, 60, 0.28); border-color: rgba(251, 146, 60, 0.75); color: #fdba74; }
  .drum-cell.on-hat   { background: rgba(234, 179, 8, 0.25); border-color: rgba(234, 179, 8, 0.75); color: #fde047; }
  .voice-cell.on-voice { background: rgba(34, 211, 238, 0.22); border-color: rgba(34, 211, 238, 0.7); color: #67e8f9; }

  .mixer-bar {
    margin-top: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--border);
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    align-items: center;
    justify-content: space-between;
  }
  .mixer-group { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .hint { font-size: 11px; color: var(--muted); margin-top: 8px; }

  /* Status bar + mini log */
  .status-bar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    font-family: ui-monospace, Menlo, monospace;
    font-size: 12px;
  }
  .status-text { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; color: #cbd5e1; }
  .mini-log {
    margin-top: 8px;
    background: #0b0d11;
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 8px;
    font-family: ui-monospace, Menlo, monospace;
    font-size: 11px;
    line-height: 1.4;
    max-height: 120px;
    overflow-y: auto;
    white-space: pre-wrap;
    display: none;
  }
</style>
</head>
<body>
<div class="wrap">
  <div class="card topbar">
    <div class="brand">
      <h1>GuitarraGears (GiGe)</h1>
      <span class="park-badge" id="parkBadge">pos=C · 134.0°</span>
    </div>
    <div class="cfg-fields">
      <div class="field"><label>ESP32 IP</label><input id="espIp" class="w-ip" type="text" value="__ESP_IP__" /></div>
      <div class="field"><label>Port</label><input id="espPort" class="w-sm" type="number" value="__ESP_PORT__" /></div>
      <div class="field"><label>Zero (°)</label><input id="zeroDeg" class="w-sm" type="number" step="0.5" value="__ZERO_DEG__" /></div>
      <div class="field"><label>Swing (±°)</label><input id="swingDeg" class="w-sm" type="number" step="1" min="5" max="45" value="__SWING_DEG__" /></div>
      <div class="field"><label>Damp (°)</label><input id="dampDeg" class="w-sm" type="number" step="0.5" min="2" max="20" value="__DAMP_DEG__" /></div>
      <button type="button" class="btn-blue" onclick="applyCfg()">APPLY CFG</button>
      <button type="button" class="btn-green" onclick="sendPad('C;0')">ZERO</button>
      <button type="button" onclick="sendPad('PING')">PING</button>
    </div>
  </div>

  <div class="card">
    <div class="pads-head">
      <div class="section-title">GiGe Live Play Pads</div>
      <div class="vel-box">
        <span>Velocity:</span>
        <input id="velSlider" type="range" min="35" max="100" step="5" value="100" oninput="velVal.textContent=this.value+'%'" />
        <span id="velVal">100%</span>
      </div>
    </div>
    <div class="pads">
      <button type="button" class="pad p-L" id="pad-L" onclick="triggerToken('L')"><span class="k">[A] 0;2</span><span class="lbl">Left Pluck</span></button>
      <button type="button" class="pad p-LR" id="pad-LR" onclick="triggerToken('LR')"><span class="k">[S] 2;2</span><span class="lbl">Combo L↔R</span></button>
      <button type="button" class="pad p-R" id="pad-R" onclick="triggerToken('R')"><span class="k">[D] 1;2</span><span class="lbl">Right Pluck</span></button>
      <button type="button" class="pad p-DL" id="pad-DL" onclick="triggerToken('DL')"><span class="k">[Q] 0;0</span><span class="lbl">Damp L</span></button>
      <button type="button" class="pad p-DR" id="pad-DR" onclick="triggerToken('DR')"><span class="k">[E] 1;0</span><span class="lbl">Damp R</span></button>
    </div>
  </div>

  <div class="card">
    <div class="seq-controls">
      <div class="seq-left">
        <button type="button" class="btn-green" id="playBtn" onclick="togglePlay()">PLAY [Space]</button>
        <button type="button" id="loopBtn" class="btn-blue" onclick="toggleLoop()">LOOP: ON</button>
        <div class="bpm-box">
          <span>BPM:</span>
          <input id="bpmSlider" type="range" min="60" max="220" step="5" value="110" oninput="bpmVal.textContent=this.value" />
          <span id="bpmVal">110</span>
        </div>
      </div>
      <div class="seq-right">
        <span class="section-title" style="margin-right:4px">Presets:</span>
        <button type="button" onclick="loadPreset('altPairs')">Alt Pairs</button>
        <button type="button" onclick="loadPreset('comboChug')">Combo Chug</button>
        <button type="button" onclick="loadPreset('rockPulse')">Rock Pulse</button>
        <button type="button" onclick="loadPreset('syncDamp')">Syncopated Damp</button>
        <button type="button" onclick="clearBeat()">Clear Beat</button>
        <button type="button" onclick="loadPreset('clear')">Clear All</button>
      </div>
    </div>

    <div class="brush-bar">
      <span class="section-title" style="margin-right:4px">GiGe Brush:</span>
      <button type="button" class="brush-btn active" data-b="CYCLE" onclick="setBrush('CYCLE')">Cycle Click</button>
      <button type="button" class="brush-btn" data-b="L" onclick="setBrush('L')">L (0;2)</button>
      <button type="button" class="brush-btn" data-b="R" onclick="setBrush('R')">R (1;2)</button>
      <button type="button" class="brush-btn" data-b="LR" onclick="setBrush('LR')">LR (2;2)</button>
      <button type="button" class="brush-btn" data-b="DL" onclick="setBrush('DL')">DL (0;0)</button>
      <button type="button" class="brush-btn" data-b="DR" onclick="setBrush('DR')">DR (1;0)</button>
      <button type="button" class="brush-btn" data-b="." onclick="setBrush('.')">Rest (·)</button>
    </div>

    <div class="lane-row">
      <div class="lane-lbl" style="color:var(--L)">GiGe</div>
      <div class="grid16" id="grid16"></div>
    </div>

    <div class="divider"></div>

    <div class="lane-row">
      <div class="lane-lbl" style="color:var(--kick)">KICK</div>
      <div class="grid16" id="gridKick"></div>
    </div>
    <div class="lane-row">
      <div class="lane-lbl" style="color:var(--snare)">SNARE</div>
      <div class="grid16" id="gridSnare"></div>
    </div>
    <div class="lane-row">
      <div class="lane-lbl" style="color:var(--hat)">HAT</div>
      <div class="grid16" id="gridHat"></div>
    </div>
    <div class="lane-row">
      <div class="lane-lbl" style="color:var(--voice)">+1 VOICE</div>
      <div class="grid16" id="gridVoice"></div>
    </div>

    <div class="mixer-bar">
      <div class="mixer-group">
        <button type="button" id="muteGigeBtn" class="btn-blue" onclick="toggleMute('gige')">GiGe: ON</button>
        <button type="button" id="muteDrumsBtn" class="btn-blue" onclick="toggleMute('drums')">Drums: ON</button>
        <button type="button" id="muteVoiceBtn" class="btn-blue" onclick="toggleMute('voice')">+1 Voice: ON</button>
        <select id="voiceWave" title="Synth Voice Waveform">
          <option value="sawtooth">Bass (Saw)</option>
          <option value="triangle">Warm (Tri)</option>
          <option value="square">8-bit (Sq)</option>
        </select>
      </div>
      <div class="mixer-group">
        <div class="bpm-box">
          <span>Vol:</span>
          <input id="audioVol" type="range" min="0" max="100" step="5" value="65" oninput="audioVolVal.textContent=this.value+'%'" />
          <span id="audioVolVal">65%</span>
        </div>
        <div class="bpm-box">
          <span>Audio Delay:</span>
          <input id="audioDelay" type="range" min="0" max="200" step="5" value="80" oninput="audioDelayVal.textContent=this.value+'ms'" />
          <span id="audioDelayVal">80ms</span>
        </div>
      </div>
    </div>

    <div class="hint">GiGe: left-click cycle/paint, right-click Soft/Accent · Drums: click toggle · +1 Voice: click cycle notes (right-click clear) · Keys: A/S/D/Q/E/Space</div>
  </div>

  <div class="card">
    <div class="status-bar">
      <div class="status-text" id="statusText">Ready — GuitarraGears (GiGe) calibrated for 134.0° ± 20°</div>
      <button type="button" onclick="toggleLog()">Log</button>
    </div>
    <div class="mini-log" id="miniLog"></div>
  </div>
</div>

<script>
const CYCLE_ORDER = ['.', 'L', 'R', 'LR', 'DL', 'DR'];
const VOICE_NOTES = ['.', 'D2', 'E2', 'F2', 'G2', 'A2', 'C3', 'D3'];
const NOTE_HZ = {
  D2: 73.42, E2: 82.41, F2: 87.31, G2: 98.00,
  A2: 110.00, C3: 130.81, D3: 146.83
};

const PRESETS = {
  altPairs: {
    gige:  ['L','L','R','R','L','L','R','R','L','L','R','R','L','L','R','R'],
    kick:  [1,0,0,0, 1,0,0,0, 1,0,0,0, 1,0,1,0],
    snare: [0,0,0,0, 1,0,0,0, 0,0,0,0, 1,0,0,0],
    hat:   [1,0,1,0, 1,0,1,0, 1,0,1,0, 1,0,1,1],
    voice: ['D2','.','D2','.','F2','.','G2','.','D2','.','D2','.','A2','.','G2','.']
  },
  comboChug: {
    gige:  ['L','LR','LR','LR','LR','LR','LR','R','L','LR','LR','LR','LR','LR','LR','R'],
    kick:  [1,0,1,0, 0,0,1,0, 1,0,1,0, 0,0,1,0],
    snare: [0,0,0,0, 1,0,0,0, 0,0,0,0, 1,0,0,1],
    hat:   [1,1,1,1, 1,1,1,1, 1,1,1,1, 1,1,1,1],
    voice: ['D2','.','D2','D2','.','.','E2','.','F2','.','F2','F2','.','.','G2','A2']
  },
  rockPulse: {
    gige:  ['L','.','L','LR','.','LR','R','.','L','.','L','LR','.','R','L','L'],
    kick:  [1,0,0,1, 0,0,1,0, 1,0,0,1, 0,0,1,0],
    snare: [0,0,0,0, 1,0,0,0, 0,0,0,0, 1,0,0,0],
    hat:   [1,0,1,0, 1,0,1,0, 1,0,1,0, 1,0,1,0],
    voice: ['D2','.','.', 'G2','.','.', 'A2','.','D2','.','.', 'C3','.','A2','G2','.']
  },
  syncDamp: {
    gige:  ['L','L','R','DR','L','.','LR','DL','R','R','L','DL','R','.','LR','R'],
    kick:  [1,0,1,0, 0,0,1,0, 1,0,0,0, 1,0,1,0],
    snare: [0,0,0,0, 1,0,0,0, 0,0,1,0, 0,0,0,1],
    hat:   [1,0,1,1, 1,0,1,0, 1,1,1,0, 1,0,1,1],
    voice: ['D2','.','A2','.','G2','.','F2','.','E2','.','G2','.','A2','.','C3','.']
  },
  clear: {
    gige:  Array(16).fill('.'),
    kick:  Array(16).fill(0),
    snare: Array(16).fill(0),
    hat:   Array(16).fill(0),
    voice: Array(16).fill('.')
  }
};

let steps = PRESETS.altPairs.gige.map(t => ({ tok: t, soft: false }));
let kickSteps = [...PRESETS.altPairs.kick];
let snareSteps = [...PRESETS.altPairs.snare];
let hatSteps = [...PRESETS.altPairs.hat];
let voiceSteps = [...PRESETS.altPairs.voice];

let brush = 'CYCLE';
let loopOn = true;
let playing = false;
let curStep = 0;
let timerId = null;
let inFlight = false;
const muteState = { gige: false, drums: false, voice: false };

// Web Audio engine
let audioCtx = null;
let noiseBuf = null;

function ensureAudio() {
  if (!audioCtx) {
    const Ctx = window.AudioContext || window.webkitAudioContext;
    audioCtx = new Ctx();
    const len = Math.floor(audioCtx.sampleRate * 0.25);
    noiseBuf = audioCtx.createBuffer(1, len, audioCtx.sampleRate);
    const ch = noiseBuf.getChannelData(0);
    for (let i = 0; i < len; i++) ch[i] = Math.random() * 2 - 1;
  }
  if (audioCtx.state === 'suspended') audioCtx.resume();
}

function masterGainVal() {
  return (parseInt(document.getElementById('audioVol').value, 10) || 0) / 100.0;
}

function playKick(t, vol) {
  const osc = audioCtx.createOscillator();
  const gain = audioCtx.createGain();
  osc.type = 'sine';
  osc.frequency.setValueAtTime(150, t);
  osc.frequency.exponentialRampToValueAtTime(46, t + 0.11);
  gain.gain.setValueAtTime(0.95 * vol, t);
  gain.gain.exponentialRampToValueAtTime(0.001, t + 0.22);
  osc.connect(gain).connect(audioCtx.destination);
  osc.start(t);
  osc.stop(t + 0.23);
}

function playSnare(t, vol) {
  const noise = audioCtx.createBufferSource();
  noise.buffer = noiseBuf;
  const hp = audioCtx.createBiquadFilter();
  hp.type = 'highpass';
  hp.frequency.setValueAtTime(1200, t);
  const ng = audioCtx.createGain();
  ng.gain.setValueAtTime(0.55 * vol, t);
  ng.gain.exponentialRampToValueAtTime(0.001, t + 0.14);
  noise.connect(hp).connect(ng).connect(audioCtx.destination);
  noise.start(t);
  noise.stop(t + 0.15);

  const osc = audioCtx.createOscillator();
  const og = audioCtx.createGain();
  osc.type = 'triangle';
  osc.frequency.setValueAtTime(185, t);
  osc.frequency.exponentialRampToValueAtTime(95, t + 0.08);
  og.gain.setValueAtTime(0.42 * vol, t);
  og.gain.exponentialRampToValueAtTime(0.001, t + 0.10);
  osc.connect(og).connect(audioCtx.destination);
  osc.start(t);
  osc.stop(t + 0.11);
}

function playHat(t, vol) {
  const noise = audioCtx.createBufferSource();
  noise.buffer = noiseBuf;
  const hp = audioCtx.createBiquadFilter();
  hp.type = 'highpass';
  hp.frequency.setValueAtTime(6800, t);
  const gain = audioCtx.createGain();
  gain.gain.setValueAtTime(0.28 * vol, t);
  gain.gain.exponentialRampToValueAtTime(0.001, t + 0.055);
  noise.connect(hp).connect(gain).connect(audioCtx.destination);
  noise.start(t);
  noise.stop(t + 0.06);
}

function playVoiceNote(t, noteName, vol, durSec) {
  const hz = NOTE_HZ[noteName];
  if (!hz) return;
  const osc = audioCtx.createOscillator();
  const filt = audioCtx.createBiquadFilter();
  const gain = audioCtx.createGain();

  osc.type = document.getElementById('voiceWave').value || 'sawtooth';
  osc.frequency.setValueAtTime(hz, t);

  filt.type = 'lowpass';
  filt.frequency.setValueAtTime(950, t);
  filt.frequency.exponentialRampToValueAtTime(220, t + durSec * 0.9);

  gain.gain.setValueAtTime(0.001, t);
  gain.gain.linearRampToValueAtTime(0.45 * vol, t + 0.012);
  gain.gain.exponentialRampToValueAtTime(0.001, t + durSec);

  osc.connect(filt).connect(gain).connect(audioCtx.destination);
  osc.start(t);
  osc.stop(t + durSec + 0.02);
}

function scheduleAudioForStep(stepIdx) {
  const vol = masterGainVal();
  if (vol <= 0.001) return;
  const needDrums = !muteState.drums && (kickSteps[stepIdx] || snareSteps[stepIdx] || hatSteps[stepIdx]);
  const needVoice = !muteState.voice && voiceSteps[stepIdx] !== '.';
  if (!needDrums && !needVoice) return;

  ensureAudio();
  const delaySec = (parseInt(document.getElementById('audioDelay').value, 10) || 0) / 1000.0;
  const t = audioCtx.currentTime + delaySec;

  if (!muteState.drums) {
    if (kickSteps[stepIdx]) playKick(t, vol);
    if (snareSteps[stepIdx]) playSnare(t, vol);
    if (hatSteps[stepIdx]) playHat(t, vol);
  }
  if (!muteState.voice && voiceSteps[stepIdx] !== '.') {
    playVoiceNote(t, voiceSteps[stepIdx], vol, Math.max(0.14, (stepMs() / 1000.0) * 0.85));
  }
}

function tokenToCmd(tok, soft) {
  const masterVel = parseInt(document.getElementById('velSlider').value, 10) || 100;
  const vel = soft ? Math.max(25, Math.round(masterVel * 0.6)) : masterVel;
  if (tok === 'L')  return '0;2;' + vel;
  if (tok === 'R')  return '1;2;' + vel;
  if (tok === 'LR') return '2;2;' + vel;
  if (tok === 'DL') return '0;0';
  if (tok === 'DR') return '1;0';
  return null;
}

function renderDrumRow(rootId, arr, onCls, sym) {
  const root = document.getElementById(rootId);
  root.innerHTML = '';
  arr.forEach((v, i) => {
    const el = document.createElement('div');
    el.className = 'drum-cell' + (i % 4 === 0 ? ' beat-start' : '') + (playing && i === curStep ? ' playing' : '') + (v ? ' ' + onCls : '');
    el.textContent = v ? sym : '·';
    el.onclick = () => {
      arr[i] = v ? 0 : 1;
      renderAllLanes();
    };
    root.appendChild(el);
  });
}

function renderVoiceRow() {
  const root = document.getElementById('gridVoice');
  root.innerHTML = '';
  voiceSteps.forEach((note, i) => {
    const el = document.createElement('div');
    el.className = 'voice-cell' + (i % 4 === 0 ? ' beat-start' : '') + (playing && i === curStep ? ' playing' : '') + (note !== '.' ? ' on-voice' : '');
    el.textContent = note;
    el.onclick = () => {
      const idx = VOICE_NOTES.indexOf(note);
      voiceSteps[i] = VOICE_NOTES[(idx + 1) % VOICE_NOTES.length];
      renderVoiceRow();
    };
    el.oncontextmenu = (ev) => {
      ev.preventDefault();
      voiceSteps[i] = '.';
      renderVoiceRow();
    };
    root.appendChild(el);
  });
}

function renderGrid() {
  const root = document.getElementById('grid16');
  root.innerHTML = '';
  steps.forEach((st, i) => {
    const el = document.createElement('div');
    el.className = 'step' + (i % 4 === 0 ? ' beat-start' : '') + (playing && i === curStep ? ' playing' : '');
    el.dataset.t = st.tok;
    el.innerHTML = `<span class="num">${i + 1}</span><span class="tok">${st.tok === '.' ? '·' : st.tok}</span><span class="vel-dot">${st.tok === '.' ? '' : (st.soft ? 'soft' : 'acc')}</span>`;
    el.onclick = () => {
      if (brush === 'CYCLE') {
        const idx = CYCLE_ORDER.indexOf(st.tok);
        st.tok = CYCLE_ORDER[(idx + 1) % CYCLE_ORDER.length];
      } else {
        st.tok = (st.tok === brush) ? '.' : brush;
      }
      renderGrid();
    };
    el.oncontextmenu = (ev) => {
      ev.preventDefault();
      if (st.tok !== '.') {
        st.soft = !st.soft;
        renderGrid();
      }
    };
    root.appendChild(el);
  });
}

function renderAllLanes() {
  renderGrid();
  renderDrumRow('gridKick', kickSteps, 'on-kick', 'K');
  renderDrumRow('gridSnare', snareSteps, 'on-snare', 'S');
  renderDrumRow('gridHat', hatSteps, 'on-hat', 'H');
  renderVoiceRow();
}

function setBrush(b) {
  brush = b;
  document.querySelectorAll('.brush-btn').forEach(btn => btn.classList.toggle('active', btn.dataset.b === b));
}

function loadPreset(name) {
  const p = PRESETS[name] || PRESETS.clear;
  steps = p.gige.map(t => ({ tok: t, soft: false }));
  kickSteps = [...p.kick];
  snareSteps = [...p.snare];
  hatSteps = [...p.hat];
  voiceSteps = [...p.voice];
  renderAllLanes();
}

function clearBeat() {
  kickSteps = Array(16).fill(0);
  snareSteps = Array(16).fill(0);
  hatSteps = Array(16).fill(0);
  voiceSteps = Array(16).fill('.');
  renderAllLanes();
}

function toggleMute(which) {
  muteState[which] = !muteState[which];
  const map = {
    gige:  ['muteGigeBtn', 'GiGe'],
    drums: ['muteDrumsBtn', 'Drums'],
    voice: ['muteVoiceBtn', '+1 Voice']
  };
  const [btnId, label] = map[which];
  const btn = document.getElementById(btnId);
  const isOn = !muteState[which];
  btn.textContent = `${label}: ${isOn ? 'ON' : 'MUTED'}`;
  btn.className = isOn ? 'btn-blue' : 'btn-muted';
}

function toggleLoop() {
  loopOn = !loopOn;
  const btn = document.getElementById('loopBtn');
  btn.textContent = 'LOOP: ' + (loopOn ? 'ON' : 'OFF');
  btn.classList.toggle('btn-blue', loopOn);
}

function toggleLog() {
  const el = document.getElementById('miniLog');
  el.style.display = (el.style.display === 'block') ? 'none' : 'block';
}

function updateParkFromReply(reply) {
  const pm = reply.match(/pos=([LCR])/);
  const dm = reply.match(/deg=([0-9.]+)/);
  if (pm && dm) {
    document.getElementById('parkBadge').textContent = `pos=${pm[1]} · ${dm[1]}°`;
  }
}

async function sendRaw(cmd) {
  const host = document.getElementById('espIp').value.trim();
  const port = parseInt(document.getElementById('espPort').value, 10) || 4242;
  inFlight = true;
  try {
    const res = await fetch('/api/send', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host, port, cmd })
    });
    const data = await res.json();
    const line = data.ok
      ? `${cmd}  ->  ${data.reply}  (${data.rtt_ms.toFixed(1)} ms)`
      : `${cmd}  ->  ERR: ${data.error}`;
    document.getElementById('statusText').textContent = line;
    if (data.ok) updateParkFromReply(data.reply);
    const logEl = document.getElementById('miniLog');
    logEl.textContent += (logEl.textContent ? '\\n' : '') + line;
    if (logEl.textContent.length > 4000) logEl.textContent = logEl.textContent.slice(-3000);
    logEl.scrollTop = logEl.scrollHeight;
  } catch (err) {
    document.getElementById('statusText').textContent = `${cmd} -> ERR: ${err}`;
  } finally {
    inFlight = false;
  }
}

function sendPad(cmd) { sendRaw(cmd); }

function applyCfg() {
  const z = parseFloat(document.getElementById('zeroDeg').value) || 134.0;
  const sw = parseFloat(document.getElementById('swingDeg').value) || 20.0;
  const dm = parseFloat(document.getElementById('dampDeg').value) || 9.0;
  sendRaw(`CFG;${z.toFixed(2)};${dm.toFixed(1)};14.0;${sw.toFixed(1)}`);
}

function triggerToken(tok, soft = false) {
  const pad = document.getElementById('pad-' + tok);
  if (pad) {
    pad.classList.add('flash');
    setTimeout(() => pad.classList.remove('flash'), 120);
  }
  const cmd = tokenToCmd(tok, soft);
  if (cmd) sendRaw(cmd);
}

function stepMs() {
  const bpm = parseInt(document.getElementById('bpmSlider').value, 10) || 110;
  return (60000 / bpm) / 2;
}

function tickStep() {
  if (!playing) return;
  const idx = curStep;
  renderAllLanes();
  scheduleAudioForStep(idx);
  const st = steps[idx];
  if (!muteState.gige && st.tok !== '.' && !inFlight) {
    triggerToken(st.tok, st.soft);
  }
  const next = idx + 1;
  if (next >= steps.length) {
    if (!loopOn) {
      stopPlay();
      return;
    }
    curStep = 0;
  } else {
    curStep = next;
  }
  timerId = setTimeout(tickStep, stepMs());
}

function stopPlay() {
  playing = false;
  if (timerId) { clearTimeout(timerId); timerId = null; }
  const btn = document.getElementById('playBtn');
  btn.textContent = 'PLAY [Space]';
  btn.className = 'btn-green';
  renderAllLanes();
}

function togglePlay() {
  if (playing) {
    stopPlay();
  } else {
    ensureAudio();
    playing = true;
    curStep = 0;
    const btn = document.getElementById('playBtn');
    btn.textContent = 'STOP [Space]';
    btn.className = 'btn-red';
    tickStep();
  }
}

document.addEventListener('keydown', (e) => {
  if (e.target.tagName === 'INPUT' || e.target.tagName === 'SELECT') return;
  const k = e.key.toLowerCase();
  if (k === ' ') { e.preventDefault(); togglePlay(); }
  else if (k === 'a') triggerToken('L');
  else if (k === 's') triggerToken('LR');
  else if (k === 'd') triggerToken('R');
  else if (k === 'q') triggerToken('DL');
  else if (k === 'e') triggerToken('DR');
});

renderAllLanes();
</script>
</body>
</html>
"""


class ReusableHTTPServer(ThreadingHTTPServer):
    allow_reuse_address = True


def udp_send(host, port, cmd, timeout=2.0):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(timeout)
    try:
        t0 = time.perf_counter()
        sock.sendto((cmd.strip() + "\n").encode("utf-8"), (host, int(port)))
        data, _ = sock.recvfrom(512)
        rtt_ms = (time.perf_counter() - t0) * 1000.0
        return data.decode("utf-8", errors="replace").strip(), rtt_ms
    finally:
        sock.close()


def make_handler(page_bytes):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            pass

        def _send_json(self, code, payload):
            body = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path not in ("/", "/index.html"):
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page_bytes)))
            self.end_headers()
            self.wfile.write(page_bytes)

        def do_POST(self):
            if self.path != "/api/send":
                self.send_error(404)
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
                req = json.loads(self.rfile.read(length).decode("utf-8"))
                host = str(req["host"]).strip()
                port = int(req["port"])
                cmd = str(req["cmd"]).strip()
            except Exception as exc:
                self._send_json(400, {"ok": False, "error": f"bad request: {exc}"})
                return

            try:
                reply, rtt_ms = udp_send(host, port, cmd)
                self._send_json(200, {"ok": True, "cmd": cmd, "reply": reply, "rtt_ms": rtt_ms})
            except socket.timeout:
                self._send_json(200, {"ok": False, "cmd": cmd, "error": "UDP timeout"})
            except Exception as exc:
                self._send_json(200, {"ok": False, "cmd": cmd, "error": str(exc)})

    return Handler


def main():
    parser = argparse.ArgumentParser(description="GuitarraGears (GiGe) Pattern Synth web UI")
    parser.add_argument("--host", default="0.0.0.0", help="HTTP bind address (default 0.0.0.0)")
    parser.add_argument("--port", type=int, default=8765, help="HTTP port (default 8765)")
    parser.add_argument("--esp-ip", default=DEFAULT_ESP_IP, help="Default ESP32 IP in UI")
    parser.add_argument("--esp-port", type=int, default=DEFAULT_ESP_PORT, help="Default ESP32 UDP port")
    parser.add_argument("--zero-deg", type=float, default=DEFAULT_ZERO_DEG, help="Default zero angle")
    parser.add_argument("--swing-deg", type=float, default=DEFAULT_SWING_DEG, help="Default swing offset")
    parser.add_argument("--damp-deg", type=float, default=DEFAULT_DAMP_DEG, help="Default damp offset")
    args = parser.parse_args()

    html = (
        HTML_PAGE.replace("__ESP_IP__", args.esp_ip)
        .replace("__ESP_PORT__", str(args.esp_port))
        .replace("__ZERO_DEG__", f"{args.zero_deg:.1f}")
        .replace("__SWING_DEG__", f"{args.swing_deg:.0f}")
        .replace("__DAMP_DEG__", f"{args.damp_deg:.1f}")
    )
    server = ReusableHTTPServer((args.host, args.port), make_handler(html.encode("utf-8")))
    print(
        f"GuitarraGears (GiGe) listening on http://{args.host}:{args.port} "
        f"(ESP32 {args.esp_ip}:{args.esp_port})",
        flush=True,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
