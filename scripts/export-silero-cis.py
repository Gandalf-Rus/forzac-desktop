#!/usr/bin/env python3
"""One-time offline exporter for the Russian voice pack (`Silero v5_cis_base`, MIT).

Reconstructs `snakers4/silero-models` `v5_cis_base.pt` (MIT, `LICENSE_CIS`) as a clean,
TorchScript-free PyTorch `nn.Module` (with real-valued iSTFT and native speed scaling) and
exports a self-contained ONNX Runtime voice pack:
  - `manifest.json` (symbols, 29 Russian speakers, sample_rate=24000, license=MIT)
  - `model.onnx`    (inputs: `input_ids [1, T]`, `speaker_id [1]`, `speed [1]`; output: `audio [1, N]`)
  - `stress_ru.bin` (if `--stress-dict` is provided)

Usage:
    python3 scripts/export-silero-cis.py \\
        --checkpoint ~/.cache/forzac-dev/v5_cis_base.pt \\
        --out ~/.local/share/forzac/voices/ru \\
        --stress-dict path/to/accents.json.gz
"""

from __future__ import annotations

import argparse
import json
import math
import pathlib
import shutil
import sys
import urllib.request

import torch
import torch.nn as nn
import torch.nn.functional as F

SILERO_CIS_URL = "https://models.silero.ai/models/tts/ru/v5_cis_base.pt"


def _copy_linear(src) -> nn.Linear:
    w = src.weight.detach().clone().float()
    b = src.bias.detach().clone().float() if src.bias is not None else None
    layer = nn.Linear(w.shape[1], w.shape[0], bias=b is not None)
    with torch.no_grad():
        layer.weight.copy_(w)
        if b is not None:
            layer.bias.copy_(b)
    return layer


def _copy_conv1d(src) -> nn.Conv1d:
    w = src.weight.detach().clone().float()
    b = src.bias.detach().clone().float() if src.bias is not None else None
    pad = src.padding[0] if isinstance(src.padding, (tuple, list)) else int(src.padding)
    stride = src.stride[0] if isinstance(src.stride, (tuple, list)) else int(src.stride)
    dilation = src.dilation[0] if isinstance(src.dilation, (tuple, list)) else int(src.dilation)
    groups = int(src.groups)
    layer = nn.Conv1d(
        w.shape[1] * groups,
        w.shape[0],
        kernel_size=w.shape[2],
        stride=stride,
        padding=pad,
        dilation=dilation,
        groups=groups,
        bias=b is not None,
    )
    with torch.no_grad():
        layer.weight.copy_(w)
        if b is not None:
            layer.bias.copy_(b)
    return layer


def _copy_layernorm(src) -> nn.LayerNorm:
    w = src.weight.detach().clone().float()
    b = src.bias.detach().clone().float()
    eps = float(getattr(src, "eps", 1e-5))
    layer = nn.LayerNorm(w.shape[0], eps=eps)
    with torch.no_grad():
        layer.weight.copy_(w)
        layer.bias.copy_(b)
    return layer


def _copy_embedding(src) -> nn.Embedding:
    w = src.weight.detach().clone().float()
    layer = nn.Embedding(w.shape[0], w.shape[1])
    with torch.no_grad():
        layer.weight.copy_(w)
    return layer


class CleanSelfAttention(nn.Module):
    """Exact ONNX-friendly multi-head self-attention matching PyTorch `nn.MultiheadAttention`."""

    def __init__(self, src_mha):
        super().__init__()
        self.num_heads = int(src_mha.num_heads)
        self.embed_dim = int(src_mha.embed_dim)
        self.head_dim = self.embed_dim // self.num_heads
        self.in_proj_weight = nn.Parameter(src_mha.in_proj_weight.detach().clone().float())
        self.in_proj_bias = nn.Parameter(src_mha.in_proj_bias.detach().clone().float())
        self.out_proj = _copy_linear(src_mha.out_proj)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        # Silero's FFTBlock uses batch_first=True: x is [B, L, E].
        B, L, E = x.shape
        qkv = F.linear(x, self.in_proj_weight, self.in_proj_bias)  # [B, L, 3E]
        q, k, v = qkv.chunk(3, dim=-1)
        q = q.view(B, L, self.num_heads, self.head_dim).transpose(1, 2).reshape(B * self.num_heads, L, self.head_dim)
        k = k.view(B, L, self.num_heads, self.head_dim).transpose(1, 2).reshape(B * self.num_heads, L, self.head_dim)
        v = v.view(B, L, self.num_heads, self.head_dim).transpose(1, 2).reshape(B * self.num_heads, L, self.head_dim)
        q = q / math.sqrt(float(self.head_dim))
        attn = F.softmax(torch.bmm(q, k.transpose(1, 2)), dim=-1)
        out = torch.bmm(attn, v)  # [B*H, L, D]
        out = out.view(B, self.num_heads, L, self.head_dim).transpose(1, 2).contiguous().view(B, L, E)
        return self.out_proj(out)


class CleanFFTBlock(nn.Module):
    def __init__(self, src_blk):
        super().__init__()
        self.self_attn = CleanSelfAttention(src_blk.self_attn)
        self.norm1 = _copy_layernorm(src_blk.norm1)
        self.conv1 = _copy_conv1d(src_blk.conv1)
        self.conv2 = _copy_conv1d(src_blk.conv2)
        self.norm2 = _copy_layernorm(src_blk.norm2)

    def forward(self, src: torch.Tensor) -> torch.Tensor:
        # Note: Silero's ForwardTransformer calls FFTBlock with [B, L, E], passing it directly to
        # MultiheadAttention (batch_first=False, so L and B are treated as seq/batch as in original code).
        src2 = self.self_attn(src)
        src = self.norm1(src + src2)
        x = src.transpose(1, 2)
        x = x + self.conv2(F.relu(self.conv1(x)))
        return self.norm2(x.transpose(1, 2))


class CleanPositionalEncoding(nn.Module):
    def __init__(self, src_pe):
        super().__init__()
        self.register_buffer("scale", src_pe.scale.detach().clone().float())
        self.register_buffer("pe", src_pe.pe.detach().clone().float())

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        # x: [L, B, E]
        return x + self.scale * self.pe[: x.shape[0], :]


def _iter_module_list(ml):
    i = 0
    while hasattr(ml, str(i)):
        yield getattr(ml, str(i))
        i += 1


class CleanForwardTransformer(nn.Module):
    def __init__(self, src_ft):
        super().__init__()
        self.pos_encoder = CleanPositionalEncoding(src_ft.pos_encoder)
        self.layers = nn.ModuleList([CleanFFTBlock(b) for b in _iter_module_list(src_ft.layers)])
        self.norm = _copy_layernorm(src_ft.norm)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = self.pos_encoder(x.transpose(0, 1)).transpose(0, 1)
        for layer in self.layers:
            x = layer(x)
        return self.norm(x)


class CleanSeriesPredictor(nn.Module):
    def __init__(self, src_pred):
        super().__init__()
        self.embedding = _copy_embedding(src_pred.embedding)
        self.speaker_embedding = _copy_embedding(src_pred.speaker_embedding)
        self.transformer = CleanForwardTransformer(src_pred.transformer)
        self.lin = _copy_linear(src_pred.lin)

    def forward(self, x: torch.Tensor, speaker_id: torch.Tensor) -> torch.Tensor:
        emb = self.embedding(x)
        spk = self.speaker_embedding(speaker_id).unsqueeze(1).expand(-1, emb.shape[1], -1)
        return self.lin(self.transformer(emb + spk))


class CleanHourGlassTransformer(nn.Module):
    def __init__(self, src_dec):
        super().__init__()
        self.shorten_factor = int(src_dec.shorten_factor)
        self.pos_encoder = CleanPositionalEncoding(src_dec.pos_encoder)
        self.pre_layers = nn.ModuleList([CleanFFTBlock(b) for b in _iter_module_list(src_dec.pre_vanilla_layers)])
        self.shorten_layers = nn.ModuleList([CleanFFTBlock(b) for b in _iter_module_list(src_dec.shorten_layers)])
        self.post_layers = nn.ModuleList([CleanFFTBlock(b) for b in _iter_module_list(src_dec.post_vanilla_layers)])
        self.avg_pool = nn.AvgPool1d(kernel_size=self.shorten_factor, stride=self.shorten_factor)
        self.upsample_proj = _copy_linear(src_dec.upsample.proj)
        self.upsample_dim = int(src_dec.upsample.dim)
        self.norm = _copy_layernorm(src_dec.norm)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        L = x.shape[1]
        x = self.pos_encoder(x.transpose(0, 1)).transpose(0, 1)
        for layer in self.pre_layers:
            x = layer(x)
        # Pad sequence length to a multiple of shorten_factor (3)
        rem = L % self.shorten_factor
        pad_len = (self.shorten_factor - rem) % self.shorten_factor
        x_pad = F.pad(x, (0, 0, 0, pad_len))
        down = self.avg_pool(x_pad.transpose(1, 2)).transpose(1, 2)
        # Exact parity with original TorchScript HourGlassTransformer (last shorten_layer consumes `down`)
        h = down
        for layer in self.shorten_layers:
            h = layer(down)
        up = self.upsample_proj(h).view(h.shape[0], -1, self.upsample_dim)
        x = (up + x_pad)[:, :L, :]
        for layer in self.post_layers:
            x = layer(x)
        return self.norm(x)


class CleanConvNeXtBlock(nn.Module):
    def __init__(self, src_blk):
        super().__init__()
        self.dwconv = _copy_conv1d(src_blk.dwconv)
        self.norm = _copy_layernorm(src_blk.norm)
        self.pwconv1 = _copy_linear(src_blk.pwconv1)
        self.pwconv2 = _copy_linear(src_blk.pwconv2)
        self.gamma = nn.Parameter(src_blk.gamma.detach().clone().float())

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        h = self.dwconv(x).transpose(1, 2)
        h = self.pwconv2(F.gelu(self.pwconv1(self.norm(h))))
        return x + (self.gamma * h).transpose(1, 2)


class CleanVocosBackbone(nn.Module):
    def __init__(self, src_bb):
        super().__init__()
        self.embed = _copy_conv1d(src_bb.embed)
        self.norm = _copy_layernorm(src_bb.norm)
        self.convnext = nn.ModuleList([CleanConvNeXtBlock(b) for b in _iter_module_list(src_bb.convnext)])
        self.final_layer_norm = _copy_layernorm(src_bb.final_layer_norm)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = self.norm(self.embed(x).transpose(1, 2)).transpose(1, 2)
        for blk in self.convnext:
            x = blk(x)
        return self.final_layer_norm(x.transpose(1, 2))


class CleanRealISTFTHead(nn.Module):
    """Exact real-valued replacement for Vocos ISTFTHead (zero complex ops, pure ONNX opset 17)."""

    def __init__(self, orig_head):
        super().__init__()
        self.out = _copy_linear(orig_head.out)
        n_fft = int(orig_head.istft.n_fft)
        hop = int(orig_head.istft.hop_length)
        assert n_fft % hop == 0
        self.hop = hop
        self.n_blocks = n_fft // hop
        self.pad = (n_fft - hop) // 2
        n_bins = n_fft // 2 + 1

        window = orig_head.istft.window.detach().clone().float()
        n = torch.arange(n_fft, dtype=torch.float64).unsqueeze(1)
        k = torch.arange(n_bins, dtype=torch.float64).unsqueeze(0)
        angles = 2.0 * math.pi * n * k / n_fft
        scale = torch.full((1, n_bins), 2.0 / n_fft, dtype=torch.float64)
        scale[0, 0] = 1.0 / n_fft
        scale[0, -1] = 1.0 / n_fft
        self.register_buffer("cos_basis", (torch.cos(angles) * scale).float() * window.unsqueeze(1))
        self.register_buffer("sin_basis", (-torch.sin(angles) * scale).float() * window.unsqueeze(1))
        self.register_buffer("win_sq", (window * window).view(self.n_blocks, hop))

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x0 = self.out(x).transpose(1, 2)
        mag, p = torch.chunk(x0, 2, dim=1)
        mag = torch.clamp(torch.exp(mag), max=100.0)
        real = mag * torch.cos(p)
        imag = mag * torch.sin(p)

        frames = torch.matmul(self.cos_basis, real) + torch.matmul(self.sin_basis, imag)
        B, _, T = frames.shape
        blocks = frames.view(B, self.n_blocks, self.hop, T)
        z1 = torch.zeros((B, self.hop, 1), dtype=frames.dtype, device=frames.device)
        z2 = torch.zeros((B, self.hop, 2), dtype=frames.dtype, device=frames.device)
        z3 = torch.zeros((B, self.hop, 3), dtype=frames.dtype, device=frames.device)
        y_blocks = (
            torch.cat([blocks[:, 0], z3], dim=2)
            + torch.cat([z1, blocks[:, 1], z2], dim=2)
            + torch.cat([z2, blocks[:, 2], z1], dim=2)
            + torch.cat([z3, blocks[:, 3]], dim=2)
        )
        y = y_blocks.transpose(1, 2).reshape(B, -1)[:, self.pad : -self.pad]

        ones_t = torch.ones((1, self.hop, T), dtype=frames.dtype, device=frames.device)
        w0 = self.win_sq[0].view(1, self.hop, 1) * ones_t
        w1 = self.win_sq[1].view(1, self.hop, 1) * ones_t
        w2 = self.win_sq[2].view(1, self.hop, 1) * ones_t
        w3 = self.win_sq[3].view(1, self.hop, 1) * ones_t
        wz1 = torch.zeros((1, self.hop, 1), dtype=frames.dtype, device=frames.device)
        wz2 = torch.zeros((1, self.hop, 2), dtype=frames.dtype, device=frames.device)
        wz3 = torch.zeros((1, self.hop, 3), dtype=frames.dtype, device=frames.device)
        env_blocks = (
            torch.cat([w0, wz3], dim=2)
            + torch.cat([wz1, w1, wz2], dim=2)
            + torch.cat([wz2, w2, wz1], dim=2)
            + torch.cat([wz3, w3], dim=2)
        )
        env = env_blocks.transpose(1, 2).reshape(1, -1)[:, self.pad : -self.pad]
        return y / env


class SileroV5Clean(nn.Module):
    def __init__(self, jm):
        super().__init__()
        self.dur_pred = CleanSeriesPredictor(jm.dur_predictor.dur_pred)
        self.pitch_pred = CleanSeriesPredictor(jm.pitch_predictor.pitch_pred)
        self.embedding = _copy_embedding(jm.tacotron.embedding)
        self.speaker_embedding = _copy_embedding(jm.tacotron.speaker_embedding)
        self.encoder = CleanForwardTransformer(jm.tacotron.encoder)
        self.pitch_proj = _copy_conv1d(jm.tacotron.pitch_proj)
        self.pitch_strength = float(jm.tacotron.pitch_strength)
        self.decoder = CleanHourGlassTransformer(jm.tacotron.decoder)
        self.lin = _copy_linear(jm.tacotron.lin)
        self.backbone = CleanVocosBackbone(jm.vocoder.backbone)
        self.head = CleanRealISTFTHead(jm.vocoder.head)
        self.register_buffer("pqmf_h", jm.vocoder.pqmf_2.H.detach().clone().float())
        self.pqmf_pad = int(jm.vocoder.pqmf_2.taps) // 2
        self.pqmf_stride = int(jm.vocoder.pqmf_2.N)

    def forward(self, input_ids: torch.Tensor, speaker_id: torch.Tensor, speed: torch.Tensor) -> torch.Tensor:
        # 1. Duration prediction with native speed scaling
        pred_log_dur = self.dur_pred(input_ids, speaker_id).squeeze(-1)  # [1, T]
        dur = torch.clamp(torch.exp(pred_log_dur) - 1.0, min=0.0)
        dur_hat = torch.round(dur / speed)
        first = torch.clamp(dur_hat[:, :1], max=5.0)
        mid = dur_hat[:, 1:-3]
        t_m3 = torch.clamp(dur_hat[:, -3:-2], max=13.0)
        t_m2 = torch.full_like(dur_hat[:, -2:-1], 13.0)
        t_m1 = torch.clamp(dur_hat[:, -1:], max=7.0)
        dur_hat = torch.cat([first, mid, t_m3, t_m2, t_m1], dim=1)

        # 2. Pitch prediction
        pitch_hat = self.pitch_pred(input_ids, speaker_id).transpose(1, 2)  # [1, 1, T]

        # 3. FastPitch encoder + length regulator + HourGlass decoder
        emb = self.embedding(input_ids)
        spk = self.speaker_embedding(speaker_id).unsqueeze(1).expand(-1, emb.shape[1], -1)
        enc_out = self.encoder(emb) + spk
        pitch_emb = self.pitch_proj(pitch_hat).transpose(1, 2) * self.pitch_strength
        cond = enc_out + pitch_emb

        # Batch=1 loop-free ONNX-friendly LengthRegulator (avoids ConcatFromSequence in opset 17)
        repeats = (torch.clamp(dur_hat[0], min=0.0) + 0.5).to(torch.int64)
        cum = torch.cumsum(repeats, dim=0)
        pos = torch.arange(cum[-1], device=cond.device, dtype=torch.int64)
        gather_idx = (pos.unsqueeze(1) >= cum.unsqueeze(0)).to(torch.int64).sum(dim=1)
        expanded = cond[:, gather_idx, :]
        mel = self.lin(self.decoder(expanded)).transpose(1, 2)  # [1, 192, M]

        # 4. Vocos ConvNeXt backbone + real-valued iSTFT + 48 kHz -> 24 kHz PQMF
        audio48 = self.head(self.backbone(mel)).unsqueeze(1)  # [1, 1, N48]
        x0 = F.conv1d(audio48, self.pqmf_h, stride=self.pqmf_stride, padding=self.pqmf_pad)
        peak = torch.max(torch.abs(x0))
        x1 = torch.where(peak <= 1.0, x0, torch.tanh(x0))
        return x1[:, 0, :]  # [1, N24]


def main() -> int:
    parser = argparse.ArgumentParser(description="Export Silero v5_cis_base (MIT) to a Forzac ONNX voice pack.")
    parser.add_argument("--out", type=pathlib.Path, required=True, help="Output directory (e.g. ~/.local/share/forzac/voices/ru)")
    parser.add_argument("--checkpoint", type=pathlib.Path, help="Local v5_cis_base.pt path (downloaded automatically if omitted)")
    parser.add_argument("--speaker", default="ru_dmitriy", help="Default Russian speaker id")
    parser.add_argument("--stress-dict", type=pathlib.Path, help="Optional stress dictionary file to copy as stress_ru.bin")
    args = parser.parse_args()

    args.out.mkdir(parents=True, exist_ok=True)
    ckpt = args.checkpoint
    if ckpt is None:
        ckpt = args.out / ".v5_cis_base.pt"
        if not ckpt.is_file():
            print(f"Downloading {SILERO_CIS_URL} ...")
            urllib.request.urlretrieve(SILERO_CIS_URL, ckpt)

    print(f"Loading {ckpt} ...")
    imp = torch.package.PackageImporter(str(ckpt))
    m = imp.load_pickle("tts_models", "model")
    pkg = m.packages[0]
    pkg.unpack_q_model()
    jm = pkg.models[0]

    clean = SileroV5Clean(jm).eval()

    # Verify exact numerical parity against original Silero TorchScript model
    sample_text = "В н+едрах т+ундры в+ыдры в г+етрах т+ырят в в+ёдра +ядра к+едров."
    speaker_ids, _ = pkg.get_speakers(args.speaker, None)
    sentences, _, break_lens, prosody_rates, prosody_pitches, sp_ids = pkg.prepare_tts_model_input(
        sample_text, ssml=False, speaker_ids=speaker_ids, lang="ru"
    )
    seq, _, _, _ = pkg.merge_batch_model(
        sentences, break_lens, prosody_rates, prosody_pitches,
        put_accent=False, put_stress_homo=False, put_yo=False, put_yo_homo=False, stress_single_vowel=False,
    )
    speed_t = torch.tensor([1.0], dtype=torch.float32)

    with torch.no_grad():
        ref_orig, _ = jm(seq, sp_ids, sr=24000)
        ref_clean = clean(seq, sp_ids, speed_t)
    max_diff = float((ref_orig - ref_clean).abs().max())
    print(f"Parity check vs original Silero: shape={tuple(ref_clean.shape)}, max_abs_diff={max_diff:.2e}")
    if max_diff > 1e-3:
        print(f"ERROR: parity check failed (max_abs_diff={max_diff})", file=sys.stderr)
        return 1

    onnx_path = args.out / "model.onnx"
    print(f"Exporting ONNX opset 17 to {onnx_path} ...")
    torch.onnx.export(
        clean,
        (seq, sp_ids, speed_t),
        str(onnx_path),
        input_names=["input_ids", "speaker_id", "speed"],
        output_names=["audio"],
        dynamic_axes={
            "input_ids": {1: "seq_len"},
            "audio": {1: "audio_len"},
        },
        opset_version=17,
        dynamo=False,
    )

    ru_speakers = {k: int(v) for k, v in pkg.speaker_to_ids[0].items() if k.startswith("ru_")}
    manifest = {
        "id": "silero-v5-cis-ru",
        "engine": "silero-v5-cis",
        "license": "MIT",
        "default_speaker": args.speaker,
        "sample_rate": 24000,
        "sos_id": int(pkg.symbol_to_id[pkg.sos_token]),
        "eos_id": int(pkg.symbol_to_id[pkg.eos_token]),
        "symbols": {k: int(v) for k, v in pkg.symbol_to_id.items()},
        "speakers": ru_speakers,
    }
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")

    if args.stress_dict and args.stress_dict.is_file():
        shutil.copyfile(args.stress_dict, args.out / "stress_ru.bin")

    print(f"Done! Exported {onnx_path.stat().st_size / (1024 * 1024):.1f} MB ONNX model + manifest.json ({len(ru_speakers)} RU voices).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
