#!/usr/bin/env swift
// Renders studio-framed App Store screenshots for iPhone 6.9" (1320x2868) and
// iPad 13" (2064x2752) using native macOS WebKit (true SF Pro typography, CSS
// mesh gradients, realistic Titanium/Aluminum device bezels, opaque RGB PNG output).
//
// Usage (from repository root):
//   swift apple/store/render-screenshots.swift
import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers
import WebKit

struct SlideSpec {
    let device: String      // "iphone-6.9" or "ipad-13"
    let width: Int
    let height: Int
    let filename: String
    let theme: String       // "dark-blue", "light-pearl", "dark-emerald", "dark-cobalt", "light-frost"
    let eyebrow: String
    let showLogo: Bool
    let headlineLine1: String
    let headlineLine2: String
    let subhead: String
    let imagePath: String
    let layout: String      // "portrait-bleed", "iphone-landscape-hero", "ipad-bleed"
    let bezelTone: String   // "dark", "silver"
    let showSpecs: Bool
}

let root = FileManager.default.currentDirectoryPath
let rawDir = "\(root)/apple/store/raw"
let outDir = "\(root)/apple/store/screenshots"

let slides: [SlideSpec] = [
    // MARK: iPhone 6.9" (1320 x 2868)
    SlideSpec(
        device: "iphone-6.9", width: 1320, height: 2868, filename: "01-hero.png",
        theme: "dark-blue", eyebrow: "DIRECT · TLS 1.3 QUIC", showLogo: true,
        headlineLine1: "Your desktop,", headlineLine2: "on any screen.",
        subhead: "Stream Mac, Windows & Linux directly — no accounts, no relay.",
        imagePath: "\(rawDir)/iphone-6.9/01-session-controls.png",
        layout: "portrait-bleed", bezelTone: "dark", showSpecs: false
    ),
    SlideSpec(
        device: "iphone-6.9", width: 1320, height: 2868, filename: "02-computers.png",
        theme: "light-pearl", eyebrow: "MAC · WINDOWS · LINUX", showLogo: false,
        headlineLine1: "Every computer,", headlineLine2: "one tap away.",
        subhead: "Pair once with a QR code. Wake, unlock, and connect.",
        imagePath: "\(rawDir)/iphone-6.9/02-computers.png",
        layout: "portrait-bleed", bezelTone: "silver", showSpecs: false
    ),
    SlideSpec(
        device: "iphone-6.9", width: 1320, height: 2868, filename: "03-fullscreen.png",
        theme: "dark-emerald", eyebrow: "AV1 · HEVC · 10-BIT COLOR", showLogo: false,
        headlineLine1: "Sharp, fluid,", headlineLine2: "full screen.",
        subhead: "Hardware-decoded up to 120 Hz with razor-sharp text.",
        imagePath: "\(rawDir)/iphone-6.9/06-session-landscape.png",
        layout: "iphone-landscape-hero", bezelTone: "dark", showSpecs: true
    ),
    SlideSpec(
        device: "iphone-6.9", width: 1320, height: 2868, filename: "04-displays.png",
        theme: "dark-cobalt", eyebrow: "EXTRA · MAIN · ONLY DISPLAY", showLogo: false,
        headlineLine1: "Make it your", headlineLine2: "second display.",
        subhead: "Extend your desktop, match resolution, or blank host screens.",
        imagePath: "\(rawDir)/iphone-6.9/04-computer-settings-dark.png",
        layout: "portrait-bleed", bezelTone: "dark", showSpecs: false
    ),
    SlideSpec(
        device: "iphone-6.9", width: 1320, height: 2868, filename: "05-controls.png",
        theme: "light-frost", eyebrow: "TRACKPAD · KEYBOARD · FACE ID", showLogo: false,
        headlineLine1: "Built for touch,", headlineLine2: "mouse & keys.",
        subhead: "Trackpad gestures, custom key strip, and zero tracking.",
        imagePath: "\(rawDir)/iphone-6.9/05-settings.png",
        layout: "portrait-bleed", bezelTone: "silver", showSpecs: false
    ),

    // MARK: iPad 13" (2064 x 2752)
    SlideSpec(
        device: "ipad-13", width: 2064, height: 2752, filename: "01-hero.png",
        theme: "dark-blue", eyebrow: "DIRECT · TLS 1.3 QUIC", showLogo: true,
        headlineLine1: "Your desktop,", headlineLine2: "on any screen.",
        subhead: "Stream Mac, Windows & Linux directly — no accounts, no relay.",
        imagePath: "\(rawDir)/ipad-13/01-session-controls.png",
        layout: "ipad-bleed", bezelTone: "dark", showSpecs: false
    ),
    SlideSpec(
        device: "ipad-13", width: 2064, height: 2752, filename: "02-computers.png",
        theme: "light-pearl", eyebrow: "MAC · WINDOWS · LINUX", showLogo: false,
        headlineLine1: "Every computer,", headlineLine2: "one tap away.",
        subhead: "Pair once with a QR code. Wake, unlock, and connect.",
        imagePath: "\(rawDir)/ipad-13/02-computers.png",
        layout: "ipad-bleed", bezelTone: "silver", showSpecs: false
    ),
    SlideSpec(
        device: "ipad-13", width: 2064, height: 2752, filename: "03-fullscreen.png",
        theme: "dark-emerald", eyebrow: "AV1 · HEVC · 10-BIT COLOR", showLogo: false,
        headlineLine1: "Sharp, fluid,", headlineLine2: "full screen.",
        subhead: "Hardware-decoded up to 120 Hz with razor-sharp text.",
        imagePath: "\(rawDir)/ipad-13/03-session-fullscreen.png",
        layout: "ipad-bleed", bezelTone: "dark", showSpecs: true
    ),
    SlideSpec(
        device: "ipad-13", width: 2064, height: 2752, filename: "04-displays.png",
        theme: "dark-cobalt", eyebrow: "EXTRA · MAIN · ONLY DISPLAY", showLogo: false,
        headlineLine1: "Make it your", headlineLine2: "second display.",
        subhead: "Extend your desktop, match resolution, or blank host screens.",
        imagePath: "\(rawDir)/ipad-13/04-computer-settings-dark.png",
        layout: "ipad-bleed", bezelTone: "dark", showSpecs: false
    ),
    SlideSpec(
        device: "ipad-13", width: 2064, height: 2752, filename: "05-controls.png",
        theme: "light-frost", eyebrow: "TRACKPAD · KEYBOARD · FACE ID", showLogo: false,
        headlineLine1: "Built for touch,", headlineLine2: "mouse & keys.",
        subhead: "Trackpad gestures, custom key strip, and zero tracking.",
        imagePath: "\(rawDir)/ipad-13/05-settings.png",
        layout: "ipad-bleed", bezelTone: "silver", showSpecs: false
    ),
]

func base64Image(_ path: String) -> String {
    guard let data = try? Data(contentsOf: URL(fileURLWithPath: path)) else {
        fputs("Missing image: \(path)\n", stderr)
        exit(1)
    }
    return "data:image/png;base64," + data.base64EncodedString()
}

let logoSVG = """
<svg viewBox="0 0 1024 1024" class="eyebrow-logo" aria-hidden="true">
  <rect width="1024" height="1024" rx="228" fill="#2458F5"/>
  <g transform="translate(532 512) skewX(-14) translate(-512 -512)" fill="none" stroke="#fff" stroke-width="64" stroke-linecap="round">
    <rect x="372" y="282" width="500" height="356" rx="72"/>
    <path d="M512 744h220"/>
    <path d="M150 362h120" opacity=".95"/>
    <path d="M96 460h174" opacity=".7"/>
    <path d="M186 558h84" opacity=".45"/>
  </g>
</svg>
"""

func makeHTML(for s: SlideSpec) -> String {
    let imgData = base64Image(s.imagePath)
    let isPad = s.device == "ipad-13"
    let isLight = s.theme.hasPrefix("light")

    let bgCSS: String
    switch s.theme {
    case "dark-blue":
        bgCSS = """
        background:
          radial-gradient(120% 70% at 50% 0%, rgba(36, 88, 245, 0.34) 0%, rgba(36, 88, 245, 0.08) 44%, transparent 72%),
          radial-gradient(95% 65% at 50% 62%, rgba(36, 88, 245, 0.26) 0%, rgba(16, 40, 120, 0.06) 55%, transparent 78%),
          linear-gradient(180deg, #060913 0%, #070B16 48%, #04060C 100%);
        """
    case "dark-emerald":
        bgCSS = """
        background:
          radial-gradient(110% 68% at 50% 52%, rgba(34, 197, 94, 0.20) 0%, rgba(16, 185, 129, 0.06) 45%, transparent 74%),
          radial-gradient(100% 60% at 50% 0%, rgba(36, 88, 245, 0.24) 0%, transparent 66%),
          linear-gradient(180deg, #050911 0%, #060C11 50%, #04070B 100%);
        """
    case "dark-cobalt":
        bgCSS = """
        background:
          radial-gradient(115% 65% at 50% 4%, rgba(56, 114, 255, 0.30) 0%, transparent 64%),
          radial-gradient(90% 65% at 50% 72%, rgba(99, 102, 241, 0.22) 0%, transparent 72%),
          linear-gradient(180deg, #070A14 0%, #0A0F20 52%, #05070E 100%);
        """
    case "light-pearl":
        bgCSS = """
        background:
          radial-gradient(110% 60% at 50% 0%, rgba(36, 88, 245, 0.13) 0%, transparent 62%),
          radial-gradient(95% 55% at 50% 80%, rgba(59, 130, 246, 0.12) 0%, transparent 72%),
          linear-gradient(180deg, #F7F9FD 0%, #EDF2FB 55%, #E3ECFA 100%);
        """
    default: // light-frost
        bgCSS = """
        background:
          radial-gradient(105% 58% at 50% 0%, rgba(36, 88, 245, 0.11) 0%, transparent 60%),
          radial-gradient(90% 55% at 50% 78%, rgba(99, 102, 241, 0.10) 0%, transparent 70%),
          linear-gradient(180deg, #F6F8FC 0%, #ECEFF7 55%, #E4EAF7 100%);
        """
    }

    let textColor = isLight ? "#0B1020" : "#F5F7FC"
    let subColor = isLight ? "rgba(18, 26, 46, 0.68)" : "rgba(220, 228, 245, 0.76)"
    let pillBg = isLight ? "rgba(36, 88, 245, 0.10)" : "rgba(255, 255, 255, 0.08)"
    let pillBorder = isLight ? "rgba(36, 88, 245, 0.22)" : "rgba(255, 255, 255, 0.16)"
    let pillText = isLight ? "#1B4CE0" : "#A8C5FF"

    let titaniumFrame = s.bezelTone == "silver"
        ? "linear-gradient(145deg, #E8ECF4 0%, #C5CCD8 22%, #DDE3EE 52%, #B5BECB 78%, #D8DEE9 100%)"
        : "linear-gradient(145deg, #5B6170 0%, #2C303A 24%, #454B59 54%, #222630 80%, #3F4554 100%)"
    let frameShadow = isLight
        ? "0 44px 110px rgba(15, 28, 64, 0.26), 0 14px 36px rgba(15, 28, 64, 0.16), 0 2px 6px rgba(15, 28, 64, 0.08)"
        : "0 50px 140px rgba(0, 0, 0, 0.78), 0 16px 42px rgba(0, 0, 0, 0.56), 0 0 120px rgba(36, 88, 245, 0.18)"

    let headerTop = isPad ? 116 : 136
    let h1Size = isPad ? 132 : 112
    let subSize = isPad ? 42 : 38
    let pillSize = isPad ? 27 : 25

    let eyebrowIcon = s.showLogo
        ? logoSVG
        : "<span class=\"pill-dot\"></span>"

    let bodyHTML: String
    if s.layout == "iphone-landscape-hero" {
        bodyHTML = """
        <div class="stage stage-landscape">
          <div class="iphone-landscape">
            <div class="hw-btn-top-1"></div>
            <div class="hw-btn-top-2"></div>
            <div class="hw-btn-bottom"></div>
            <div class="iphone-land-inner">
              <img src="\(imgData)" alt="" />
              <div class="island-left"></div>
            </div>
          </div>

          <div class="spec-grid">
            <div class="spec-card">
              <div class="spec-val">120 Hz</div>
              <div class="spec-lbl">ProMotion Fluid</div>
            </div>
            <div class="spec-card">
              <div class="spec-val">10-bit</div>
              <div class="spec-lbl">AV1 &amp; HEVC HDR</div>
            </div>
            <div class="spec-card">
              <div class="spec-val">Direct</div>
              <div class="spec-lbl">TLS 1.3 QUIC</div>
            </div>
          </div>

          <div class="feature-strip">
            <div class="feature-pill">Sound &amp; Mic</div>
            <div class="feature-pill">Camera</div>
            <div class="feature-pill">Clipboard</div>
            <div class="feature-pill">File Transfer</div>
            <div class="feature-pill">Gamepads</div>
            <div class="feature-pill">Apple Pencil</div>
          </div>

          <div class="direct-card">
            <div class="direct-node">
              <div class="direct-badge">iPhone &amp; iPad</div>
              <div class="direct-sub">Hardware decode</div>
            </div>
            <div class="direct-link">
              <div class="direct-proto">TLS 1.3 · QUIC</div>
              <div class="direct-line"></div>
              <div class="direct-hint">End-to-end encrypted</div>
            </div>
            <div class="direct-node">
              <div class="direct-badge">Your Computer</div>
              <div class="direct-sub">Mac · Windows · Linux</div>
            </div>
          </div>

          <div class="privacy-foot">
            <span class="foot-dot"></span>
            No accounts · No cloud servers · Zero data collected
          </div>
        </div>
        """
    } else if s.layout == "ipad-bleed" {
        let specsRow = s.showSpecs ? """
          <div class="ipad-specs">
            <div class="ipad-spec-pill"><b>120 Hz</b> ProMotion</div>
            <div class="ipad-spec-pill"><b>10-bit</b> AV1 &amp; HEVC</div>
            <div class="ipad-spec-pill"><b>Direct</b> TLS 1.3 QUIC</div>
          </div>
        """ : ""
        let ipadTopGap = s.showSpecs ? 52 : 68
        bodyHTML = """
        \(specsRow)
        <div class="stage stage-ipad" style="margin-top: \(ipadTopGap)px;">
          <div class="ipad-frame">
            <div class="ipad-inner">
              <div class="ipad-cam"></div>
              <img src="\(imgData)" alt="" />
            </div>
          </div>
        </div>
        """
    } else {
        // portrait-bleed iPhone
        bodyHTML = """
        <div class="stage stage-iphone">
          <div class="iphone-frame">
            <div class="hw-btn-left-1"></div>
            <div class="hw-btn-left-2"></div>
            <div class="hw-btn-left-3"></div>
            <div class="hw-btn-right"></div>
            <div class="iphone-inner">
              <img src="\(imgData)" alt="" />
              <div class="dynamic-island"></div>
            </div>
          </div>
        </div>
        """
    }

    return """
    <!doctype html>
    <html>
    <head>
    <meta charset="utf-8">
    <style>
      * { box-sizing: border-box; margin: 0; padding: 0; }
      html, body {
        width: \(s.width)px;
        height: \(s.height)px;
        overflow: hidden;
        font-family: -apple-system, "SF Pro Display", "SF Pro Text", sans-serif;
        -webkit-font-smoothing: antialiased;
        \(bgCSS)
        color: \(textColor);
        position: relative;
      }
      /* Subtle studio vignette + anti-banding sheen */
      body::after {
        content: "";
        position: absolute;
        inset: 0;
        pointer-events: none;
        background: radial-gradient(120% 95% at 50% 50%, transparent 55%, rgba(0,0,0,\(isLight ? "0.04" : "0.28")) 100%);
      }
      .canvas {
        position: relative;
        z-index: 1;
        width: 100%;
        height: 100%;
        display: flex;
        flex-direction: column;
        align-items: center;
        padding-top: \(headerTop)px;
      }
      .header {
        display: flex;
        flex-direction: column;
        align-items: center;
        text-align: center;
        padding: 0 \(isPad ? 140 : 88)px;
      }
      .eyebrow {
        display: inline-flex;
        align-items: center;
        gap: 14px;
        padding: 13px 26px;
        border-radius: 999px;
        background: \(pillBg);
        border: 1.5px solid \(pillBorder);
        color: \(pillText);
        font-size: \(pillSize)px;
        font-weight: 700;
        letter-spacing: 0.085em;
        margin-bottom: \(isPad ? 36 : 38)px;
        backdrop-filter: blur(16px);
        -webkit-backdrop-filter: blur(16px);
      }
      .eyebrow-logo {
        width: \(isPad ? 34 : 32)px;
        height: \(isPad ? 34 : 32)px;
        display: block;
        border-radius: 8px;
        box-shadow: 0 2px 10px rgba(36, 88, 245, 0.45);
      }
      .pill-dot {
        width: 11px;
        height: 11px;
        border-radius: 50%;
        background: \(isLight ? "#2458F5" : "#60A5FA");
        box-shadow: 0 0 12px \(isLight ? "rgba(36,88,245,0.45)" : "rgba(96,165,250,0.85)");
      }
      h1 {
        font-size: \(h1Size)px;
        line-height: 1.04;
        font-weight: 760;
        letter-spacing: -0.036em;
        color: \(textColor);
        margin-bottom: \(isPad ? 26 : 28)px;
      }
      .subhead {
        font-size: \(subSize)px;
        line-height: 1.32;
        font-weight: 450;
        letter-spacing: -0.012em;
        color: \(subColor);
        max-width: \(isPad ? 1460 : 1080)px;
        text-wrap: balance;
      }

      /* iPhone portrait hero frame */
      .stage {
        width: 100%;
        flex: 1;
        display: flex;
        flex-direction: column;
        align-items: center;
        position: relative;
      }
      .stage-iphone {
        margin-top: 66px;
        justify-content: flex-start;
      }
      .iphone-frame {
        position: relative;
        width: 1094px;
        padding: 13px;
        border-radius: 148px;
        background: \(titaniumFrame);
        box-shadow: \(frameShadow), inset 0 0 0 1.5px rgba(255,255,255,\(s.bezelTone == "silver" ? "0.75" : "0.26"));
      }
      .iphone-inner {
        position: relative;
        width: 100%;
        padding: 20px;
        border-radius: 136px;
        background: #050507;
        box-shadow: inset 0 0 0 2px rgba(255,255,255,0.06);
      }
      .iphone-inner img {
        display: block;
        width: 100%;
        height: auto;
        border-radius: 118px;
      }
      .dynamic-island {
        position: absolute;
        top: 46px;
        left: 50%;
        transform: translateX(-50%);
        width: 264px;
        height: 76px;
        border-radius: 38px;
        background: #000000;
        box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08);
      }
      .hw-btn-left-1, .hw-btn-left-2, .hw-btn-left-3, .hw-btn-right {
        position: absolute;
        background: \(s.bezelTone == "silver" ? "#B8C0CE" : "#3B404D");
        border-radius: 4px;
      }
      .hw-btn-left-1 { left: -6px; top: 340px; width: 6px; height: 78px; }
      .hw-btn-left-2 { left: -6px; top: 472px; width: 6px; height: 152px; }
      .hw-btn-left-3 { left: -6px; top: 656px; width: 6px; height: 152px; }
      .hw-btn-right  { right: -6px; top: 530px; width: 6px; height: 224px; }

      /* iPhone Slide 3: Landscape Hardware Showcase + Spec Cards */
      .stage-landscape {
        margin-top: 96px;
        justify-content: flex-start;
        padding: 0 50px;
        gap: 54px;
      }
      .iphone-landscape {
        position: relative;
        width: 1220px;
        padding: 11px;
        border-radius: 92px;
        background: \(titaniumFrame);
        box-shadow: 0 46px 120px rgba(0,0,0,0.82), 0 0 140px rgba(34, 197, 94, 0.16), inset 0 0 0 1.5px rgba(255,255,255,0.28);
      }
      .iphone-land-inner {
        position: relative;
        width: 100%;
        padding: 15px;
        border-radius: 82px;
        background: #050507;
      }
      .iphone-land-inner img {
        display: block;
        width: 100%;
        height: auto;
        border-radius: 68px;
      }
      .island-left {
        position: absolute;
        left: 34px;
        top: 50%;
        transform: translateY(-50%);
        width: 38px;
        height: 138px;
        border-radius: 20px;
        background: #000;
        box-shadow: inset 0 0 0 1px rgba(255,255,255,0.08);
      }
      .hw-btn-top-1 { position: absolute; top: -5px; left: 260px; width: 92px; height: 5px; background: #3B404D; border-radius: 3px; }
      .hw-btn-top-2 { position: absolute; top: -5px; left: 374px; width: 92px; height: 5px; background: #3B404D; border-radius: 3px; }
      .hw-btn-bottom { position: absolute; bottom: -5px; left: 320px; width: 140px; height: 5px; background: #3B404D; border-radius: 3px; }

      .spec-grid {
        width: 100%;
        display: grid;
        grid-template-columns: repeat(3, 1fr);
        gap: 24px;
        margin-top: 26px;
      }
      .spec-card {
        background: rgba(255, 255, 255, 0.055);
        border: 1.5px solid rgba(255, 255, 255, 0.12);
        border-radius: 38px;
        padding: 44px 24px;
        text-align: center;
        backdrop-filter: blur(20px);
        -webkit-backdrop-filter: blur(20px);
        box-shadow: 0 20px 44px rgba(0, 0, 0, 0.28);
      }
      .spec-val {
        font-size: 64px;
        font-weight: 760;
        letter-spacing: -0.03em;
        color: #FFFFFF;
        margin-bottom: 10px;
      }
      .spec-lbl {
        font-size: 27px;
        font-weight: 520;
        color: rgba(215, 226, 245, 0.72);
      }
      .feature-strip {
        display: flex;
        flex-wrap: wrap;
        justify-content: center;
        gap: 18px;
        max-width: 1120px;
      }
      .feature-pill {
        padding: 20px 36px;
        border-radius: 999px;
        background: rgba(36, 88, 245, 0.14);
        border: 1.5px solid rgba(110, 160, 255, 0.28);
        color: #D7E5FF;
        font-size: 31px;
        font-weight: 600;
        letter-spacing: -0.01em;
      }
      .direct-card {
        width: 100%;
        margin-top: 10px;
        padding: 46px 44px;
        border-radius: 40px;
        background: rgba(255, 255, 255, 0.045);
        border: 1.5px solid rgba(255, 255, 255, 0.11);
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 28px;
        backdrop-filter: blur(20px);
        -webkit-backdrop-filter: blur(20px);
      }
      .direct-node {
        text-align: center;
        flex: 0 0 320px;
      }
      .direct-badge {
        font-size: 36px;
        font-weight: 700;
        color: #FFFFFF;
        letter-spacing: -0.02em;
        margin-bottom: 8px;
      }
      .direct-sub {
        font-size: 25px;
        color: rgba(210, 224, 245, 0.68);
      }
      .direct-link {
        flex: 1;
        display: flex;
        flex-direction: column;
        align-items: center;
        gap: 14px;
      }
      .direct-proto {
        font-size: 24px;
        font-weight: 700;
        letter-spacing: 0.08em;
        color: #89B4FA;
      }
      .direct-line {
        width: 100%;
        height: 3px;
        background: linear-gradient(90deg, rgba(137,180,250,0.12), #60A5FA 50%, rgba(137,180,250,0.12));
        border-radius: 2px;
      }
      .direct-hint {
        font-size: 23px;
        color: rgba(200, 215, 238, 0.62);
      }
      .privacy-foot {
        margin-top: auto;
        margin-bottom: 92px;
        display: inline-flex;
        align-items: center;
        gap: 16px;
        font-size: 31px;
        font-weight: 500;
        color: rgba(200, 215, 238, 0.72);
      }
      .foot-dot {
        width: 14px;
        height: 14px;
        border-radius: 50%;
        background: #4ADE80;
        box-shadow: 0 0 16px rgba(74, 222, 128, 0.85);
      }

      /* iPad Pro 13" hero frame */
      .ipad-specs {
        display: flex;
        gap: 22px;
        margin-top: 40px;
      }
      .ipad-spec-pill {
        padding: 18px 34px;
        border-radius: 999px;
        background: rgba(255, 255, 255, 0.075);
        border: 1.5px solid rgba(255, 255, 255, 0.15);
        color: rgba(226, 234, 248, 0.84);
        font-size: 30px;
        font-weight: 500;
      }
      .ipad-spec-pill b {
        color: #FFFFFF;
        font-weight: 720;
        margin-right: 6px;
      }
      .stage-ipad {
        justify-content: flex-start;
      }
      .ipad-frame {
        position: relative;
        width: 1736px;
        padding: 14px;
        border-radius: 82px;
        background: \(titaniumFrame);
        box-shadow: \(frameShadow), inset 0 0 0 1.5px rgba(255,255,255,\(s.bezelTone == "silver" ? "0.78" : "0.24"));
      }
      .ipad-inner {
        position: relative;
        width: 100%;
        padding: 36px;
        border-radius: 70px;
        background: #070709;
        box-shadow: inset 0 0 0 2px rgba(255,255,255,0.06);
      }
      .ipad-cam {
        position: absolute;
        top: 13px;
        left: 50%;
        transform: translateX(-50%);
        width: 11px;
        height: 11px;
        border-radius: 50%;
        background: #1B2232;
        box-shadow: inset 0 0 2px rgba(120, 170, 255, 0.5);
      }
      .ipad-inner img {
        display: block;
        width: 100%;
        height: auto;
        border-radius: 38px;
      }
    </style>
    </head>
    <body>
      <div class="canvas">
        <div class="header">
          <div class="eyebrow">\(eyebrowIcon)<span>\(s.eyebrow)</span></div>
          <h1>\(s.headlineLine1)<br>\(s.headlineLine2)</h1>
          <p class="subhead">\(s.subhead)</p>
        </div>
        \(bodyHTML)
      </div>
    </body>
    </html>
    """
}

// Writes an opaque (no-alpha) sRGB PNG of exact pixel dimensions width x height.
func writeOpaquePNG(_ cgImage: CGImage, width: Int, height: Int, to path: String) throws {
    let cs = CGColorSpace(name: CGColorSpace.sRGB)!
    guard let ctx = CGContext(
        data: nil,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: width * 4,
        space: cs,
        bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
    ) else {
        throw NSError(domain: "render", code: 1, userInfo: [NSLocalizedDescriptionKey: "CGContext failed"])
    }
    ctx.interpolationQuality = .high
    ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
    guard let outImg = ctx.makeImage() else {
        throw NSError(domain: "render", code: 2, userInfo: [NSLocalizedDescriptionKey: "makeImage failed"])
    }
    let url = URL(fileURLWithPath: path)
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
        throw NSError(domain: "render", code: 3, userInfo: [NSLocalizedDescriptionKey: "CGImageDestination failed"])
    }
    CGImageDestinationAddImage(dest, outImg, nil)
    guard CGImageDestinationFinalize(dest) else {
        throw NSError(domain: "render", code: 4, userInfo: [NSLocalizedDescriptionKey: "finalize failed"])
    }
}

final class Renderer: NSObject, NSApplicationDelegate, WKNavigationDelegate {
    var index = 0
    var window: NSWindow?
    var webView: WKWebView?

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        renderNext()
    }

    func renderNext() {
        guard index < slides.count else {
            print("Done rendering \(slides.count) studio screenshots.")
            NSApp.terminate(nil)
            return
        }
        let s = slides[index]
        let rect = NSRect(x: -5000, y: -5000, width: s.width, height: s.height)
        let w = NSWindow(contentRect: rect, styleMask: [.borderless], backing: .buffered, defer: false)
        let cfg = WKWebViewConfiguration()
        let wv = WKWebView(frame: NSRect(x: 0, y: 0, width: s.width, height: s.height), configuration: cfg)
        wv.navigationDelegate = self
        w.contentView = wv
        self.window = w
        self.webView = wv
        wv.loadHTMLString(makeHTML(for: s), baseURL: nil)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let s = slides[index]
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
            let snapCfg = WKSnapshotConfiguration()
            snapCfg.rect = CGRect(x: 0, y: 0, width: s.width, height: s.height)
            snapCfg.snapshotWidth = NSNumber(value: s.width)
            webView.takeSnapshot(with: snapCfg) { image, error in
                if let error {
                    fputs("Snapshot error on \(s.filename): \(error)\n", stderr)
                    exit(1)
                }
                guard let image,
                      let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                    fputs("No CGImage for \(s.filename)\n", stderr)
                    exit(1)
                }
                let outPath = "\(outDir)/\(s.device)/\(s.filename)"
                do {
                    try writeOpaquePNG(cg, width: s.width, height: s.height, to: outPath)
                    print("Rendered \(s.device)/\(s.filename) (\(s.width)x\(s.height))")
                } catch {
                    fputs("Write failed for \(outPath): \(error)\n", stderr)
                    exit(1)
                }
                self.index += 1
                self.renderNext()
            }
        }
    }
}

let app = NSApplication.shared
let delegate = Renderer()
app.delegate = delegate
app.run()
