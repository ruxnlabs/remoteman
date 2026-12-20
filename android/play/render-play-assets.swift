#!/usr/bin/env swift
// Renders studio-framed Google Play Store graphics for remoteman (com.ruxn.remoteman):
//   - 5 Phone screenshots (1080x1920, exact 9:16, opaque RGB PNG)
//   - 3 Tablet 10" screenshots (1920x1080, exact 16:9, opaque RGB PNG)
//   - 1 Feature Graphic (1024x500, opaque RGB PNG)
//
// Android TV screenshots (android/play/tv-screenshot-*-1920x1080.png) are kept
// unaltered as required by Google Play TV quality guideline TV-G4.
//
// Usage (from repository root):
//   swift android/play/render-play-assets.swift
import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers
import WebKit

struct PlayAsset {
    let outPath: String
    let width: Int
    let height: Int
    let html: String
}

let root = FileManager.default.currentDirectoryPath
let playDir = "\(root)/android/play"
let phoneComp = "\(playDir)/phone-screenshot-computers-1080x2400.png"
let phoneSettings = "\(playDir)/phone-screenshot-settings-1080x2400.png"
let tvComp = "\(playDir)/tv-screenshot-computers-1920x1080.png"
let tvSettings = "\(playDir)/tv-screenshot-settings-1920x1080.png"
// Real desktop stream capture (cropped slightly to omit any mobile edge indicator)
let desktopShot = "\(root)/site/public/shots/mac-viewer.jpg"
let desktopWinShot = "\(root)/site/public/shots/windows-viewer.jpg"

func dataURI(_ path: String) -> String {
    guard let data = try? Data(contentsOf: URL(fileURLWithPath: path)) else {
        fputs("Missing image: \(path)\n", stderr)
        exit(1)
    }
    let mime = path.lowercased().hasSuffix(".png") ? "image/png" : "image/jpeg"
    return "data:\(mime);base64," + data.base64EncodedString()
}

let uriPhoneComp = dataURI(phoneComp)
let uriPhoneSettings = dataURI(phoneSettings)
let uriTvComp = dataURI(tvComp)
let uriTvSettings = dataURI(tvSettings)
let uriDesktop = dataURI(desktopShot)
let uriDesktopWin = dataURI(desktopWinShot)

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

func themeBackground(_ theme: String) -> (bg: String, isLight: Bool) {
    switch theme {
    case "dark-blue":
        return ("""
        background:
          radial-gradient(120% 70% at 50% 0%, rgba(36, 88, 245, 0.36) 0%, rgba(36, 88, 245, 0.08) 44%, transparent 72%),
          radial-gradient(95% 65% at 50% 66%, rgba(36, 88, 245, 0.28) 0%, rgba(16, 40, 120, 0.06) 55%, transparent 78%),
          linear-gradient(180deg, #060913 0%, #070B16 48%, #04060C 100%);
        """, false)
    case "dark-emerald":
        return ("""
        background:
          radial-gradient(110% 65% at 50% 50%, rgba(34, 197, 94, 0.18) 0%, rgba(16, 185, 129, 0.05) 45%, transparent 74%),
          radial-gradient(100% 60% at 50% 0%, rgba(36, 88, 245, 0.28) 0%, transparent 66%),
          linear-gradient(180deg, #050911 0%, #060C12 50%, #04070B 100%);
        """, false)
    case "dark-cobalt":
        return ("""
        background:
          radial-gradient(115% 65% at 50% 4%, rgba(56, 114, 255, 0.30) 0%, transparent 64%),
          radial-gradient(90% 65% at 50% 72%, rgba(99, 102, 241, 0.24) 0%, transparent 72%),
          linear-gradient(180deg, #070A14 0%, #0A0F20 52%, #05070E 100%);
        """, false)
    case "dark-tv":
        return ("""
        background:
          radial-gradient(110% 62% at 50% 46%, rgba(99, 102, 241, 0.26) 0%, transparent 66%),
          radial-gradient(100% 55% at 50% 0%, rgba(36, 88, 245, 0.28) 0%, transparent 62%),
          linear-gradient(180deg, #060812 0%, #090C19 52%, #04060B 100%);
        """, false)
    default: // light-pearl
        return ("""
        background:
          radial-gradient(110% 60% at 50% 0%, rgba(36, 88, 245, 0.14) 0%, transparent 62%),
          radial-gradient(95% 55% at 50% 80%, rgba(59, 130, 246, 0.12) 0%, transparent 72%),
          linear-gradient(180deg, #F7F9FD 0%, #EDF2FB 55%, #E3ECFA 100%);
        """, true)
    }
}

func phonePage(
    theme: String, eyebrow: String, showLogo: Bool,
    line1: String, line2: String, subhead: String,
    body: String, extraCSS: String = ""
) -> String {
    let t = themeBackground(theme)
    let textColor = t.isLight ? "#0B1020" : "#F5F7FC"
    let subColor = t.isLight ? "rgba(18, 26, 46, 0.68)" : "rgba(220, 228, 245, 0.78)"
    let pillBg = t.isLight ? "rgba(36, 88, 245, 0.10)" : "rgba(255, 255, 255, 0.08)"
    let pillBorder = t.isLight ? "rgba(36, 88, 245, 0.22)" : "rgba(255, 255, 255, 0.16)"
    let pillText = t.isLight ? "#1B4CE0" : "#A8C5FF"
    let iconHTML = showLogo ? logoSVG : "<span class=\"pill-dot\"></span>"

    return """
    <!doctype html>
    <html>
    <head><meta charset="utf-8"><style>
      * { box-sizing: border-box; margin: 0; padding: 0; }
      html, body {
        width: 1080px; height: 1920px; overflow: hidden;
        font-family: -apple-system, "SF Pro Display", Roboto, sans-serif;
        -webkit-font-smoothing: antialiased;
        \(t.bg)
        color: \(textColor);
        position: relative;
      }
      body::after {
        content: ""; position: absolute; inset: 0; pointer-events: none;
        background: radial-gradient(120% 95% at 50% 50%, transparent 55%, rgba(0,0,0,\(t.isLight ? "0.04" : "0.28")) 100%);
      }
      .canvas {
        position: relative; z-index: 1; width: 100%; height: 100%;
        display: flex; flex-direction: column; align-items: center;
        padding-top: 86px;
      }
      .header {
        display: flex; flex-direction: column; align-items: center; text-align: center;
        padding: 0 64px;
      }
      .eyebrow {
        display: inline-flex; align-items: center; gap: 11px;
        padding: 10px 20px; border-radius: 999px;
        background: \(pillBg); border: 1.5px solid \(pillBorder); color: \(pillText);
        font-size: 20px; font-weight: 700; letter-spacing: 0.085em;
        margin-bottom: 26px;
      }
      .eyebrow-logo { width: 26px; height: 26px; border-radius: 6px; display: block; }
      .pill-dot {
        width: 9px; height: 9px; border-radius: 50%;
        background: \(t.isLight ? "#2458F5" : "#60A5FA");
        box-shadow: 0 0 10px \(t.isLight ? "rgba(36,88,245,0.45)" : "rgba(96,165,250,0.85)");
      }
      h1 {
        font-size: 86px; line-height: 1.04; font-weight: 760; letter-spacing: -0.036em;
        color: \(textColor); margin-bottom: 18px;
      }
      .subhead {
        font-size: 29px; line-height: 1.32; font-weight: 450; letter-spacing: -0.01em;
        color: \(subColor); max-width: 900px; text-wrap: balance;
      }
      .stage {
        width: 100%; flex: 1; display: flex; flex-direction: column; align-items: center;
      }
      /* Sleek Android Flagship Bezel (punch-hole camera, crisp Titanium rim) */
      .android-portrait {
        margin-top: 46px;
        position: relative; width: 760px; padding: 10px; border-radius: 74px;
        background: linear-gradient(145deg, #5F6676 0%, #2B303B 26%, #495060 54%, #212530 82%, #3E4554 100%);
        box-shadow: 0 42px 110px rgba(0,0,0,0.78), 0 0 100px rgba(36,88,245,0.20), inset 0 0 0 1.5px rgba(255,255,255,0.26);
      }
      .android-portrait.silver {
        background: linear-gradient(145deg, #E8ECF4 0%, #C5CCD8 26%, #DDE3EE 54%, #B3BCCB 82%, #D7DEE9 100%);
        box-shadow: 0 38px 96px rgba(15,28,64,0.28), 0 10px 28px rgba(15,28,64,0.16), inset 0 0 0 1.5px rgba(255,255,255,0.78);
      }
      .android-inner {
        position: relative; width: 100%; padding: 14px; border-radius: 65px; background: #060709;
      }
      .android-inner img {
        display: block; width: 100%; height: auto; border-radius: 52px;
      }
      .punch-hole {
        position: absolute; top: 26px; left: 50%; transform: translateX(-50%);
        width: 24px; height: 24px; border-radius: 50%;
        background: #020305;
        box-shadow: inset 0 0 0 2px rgba(255,255,255,0.08), 0 0 4px rgba(0,0,0,0.7);
      }
      .btn-r1, .btn-r2 {
        position: absolute; right: -5px; width: 5px; border-radius: 3px; background: #3D4352;
      }
      .android-portrait.silver .btn-r1, .android-portrait.silver .btn-r2 { background: #B8C0CE; }
      .btn-r1 { top: 280px; height: 112px; }
      .btn-r2 { top: 430px; height: 68px; }

      /* Landscape Android flagship bezel */
      .android-land {
        position: relative; width: 976px; padding: 9px; border-radius: 54px;
        background: linear-gradient(145deg, #5F6676 0%, #2B303B 26%, #495060 54%, #212530 82%, #3E4554 100%);
        box-shadow: 0 40px 100px rgba(0,0,0,0.80), 0 0 110px rgba(34,197,94,0.16), inset 0 0 0 1.5px rgba(255,255,255,0.26);
      }
      .android-land-inner {
        position: relative; width: 100%; padding: 12px; border-radius: 46px; background: #050608;
      }
      .android-land-inner img {
        display: block; width: 100%; height: 520px; object-fit: cover; border-radius: 35px;
      }
      .punch-left {
        position: absolute; left: 24px; top: 50%; transform: translateY(-50%);
        width: 18px; height: 18px; border-radius: 50%; background: #000;
        box-shadow: inset 0 0 0 1.5px rgba(255,255,255,0.10);
      }

      /* Modern 4K TV Bezel */
      .tv-wrap {
        display: flex; flex-direction: column; align-items: center;
      }
      .tv-frame {
        width: 980px; padding: 10px; border-radius: 26px;
        background: linear-gradient(145deg, #4B5160 0%, #1F232C 40%, #373D4A 80%, #1A1D24 100%);
        box-shadow: 0 44px 110px rgba(0,0,0,0.82), 0 0 120px rgba(36,88,245,0.22), inset 0 0 0 1px rgba(255,255,255,0.22);
      }
      .tv-inner {
        border-radius: 18px; overflow: hidden; background: #050608;
      }
      .tv-inner img { display: block; width: 100%; height: auto; }
      .tv-stand {
        width: 240px; height: 14px; margin-top: 12px; border-radius: 7px;
        background: linear-gradient(180deg, #3A404D 0%, #1A1E26 100%);
        box-shadow: 0 12px 28px rgba(0,0,0,0.6);
      }

      .spec-grid {
        width: 976px; display: grid; grid-template-columns: repeat(3, 1fr); gap: 18px;
      }
      .spec-card {
        background: rgba(255,255,255,0.055); border: 1.5px solid rgba(255,255,255,0.12);
        border-radius: 28px; padding: 30px 18px; text-align: center;
      }
      .spec-val { font-size: 46px; font-weight: 760; letter-spacing: -0.03em; color: #FFF; margin-bottom: 6px; }
      .spec-lbl { font-size: 21px; font-weight: 500; color: rgba(215,226,245,0.72); }

      .pill-strip {
        display: flex; flex-wrap: wrap; justify-content: center; gap: 14px; max-width: 960px;
      }
      .fpill {
        padding: 15px 28px; border-radius: 999px;
        background: rgba(36,88,245,0.14); border: 1.5px solid rgba(110,160,255,0.28);
        color: #D7E5FF; font-size: 24px; font-weight: 600;
      }
      .direct-card {
        width: 976px; padding: 34px 36px; border-radius: 30px;
        background: rgba(255,255,255,0.045); border: 1.5px solid rgba(255,255,255,0.11);
        display: flex; align-items: center; justify-content: space-between; gap: 22px;
      }
      .dnode { text-align: center; flex: 0 0 270px; }
      .dbadge { font-size: 28px; font-weight: 700; color: #FFF; margin-bottom: 5px; }
      .dsub { font-size: 20px; color: rgba(210,224,245,0.68); }
      .dlink { flex: 1; display: flex; flex-direction: column; align-items: center; gap: 10px; }
      .dproto { font-size: 19px; font-weight: 700; letter-spacing: 0.08em; color: #89B4FA; }
      .dline { width: 100%; height: 2.5px; background: linear-gradient(90deg, rgba(137,180,250,0.12), #60A5FA 50%, rgba(137,180,250,0.12)); }
      .dhint { font-size: 18px; color: rgba(200,215,238,0.62); }
      .pfoot {
        margin-top: auto; margin-bottom: 56px;
        display: inline-flex; align-items: center; gap: 12px;
        font-size: 24px; font-weight: 500; color: rgba(200,215,238,0.72);
      }
      .fdot { width: 11px; height: 11px; border-radius: 50%; background: #4ADE80; box-shadow: 0 0 12px rgba(74,222,128,0.85); }
      \(extraCSS)
    </style></head>
    <body>
      <div class="canvas">
        <div class="header">
          <div class="eyebrow">\(iconHTML)<span>\(eyebrow)</span></div>
          <h1>\(line1)<br>\(line2)</h1>
          <p class="subhead">\(subhead)</p>
        </div>
        \(body)
      </div>
    </body></html>
    """
}

func tabletPage(
    theme: String, eyebrow: String, showLogo: Bool,
    line1: String, line2: String, subhead: String,
    pills: [String], rightHTML: String
) -> String {
    let t = themeBackground(theme)
    let textColor = t.isLight ? "#0B1020" : "#F5F7FC"
    let subColor = t.isLight ? "rgba(18, 26, 46, 0.68)" : "rgba(220, 228, 245, 0.78)"
    let pillBg = t.isLight ? "rgba(36, 88, 245, 0.10)" : "rgba(255, 255, 255, 0.08)"
    let pillBorder = t.isLight ? "rgba(36, 88, 245, 0.22)" : "rgba(255, 255, 255, 0.16)"
    let pillText = t.isLight ? "#1B4CE0" : "#A8C5FF"
    let chipBg = t.isLight ? "rgba(36, 88, 245, 0.10)" : "rgba(36, 88, 245, 0.16)"
    let chipBorder = t.isLight ? "rgba(36, 88, 245, 0.20)" : "rgba(110, 160, 255, 0.30)"
    let chipText = t.isLight ? "#1B4CE0" : "#D7E5FF"
    let iconHTML = showLogo ? logoSVG : "<span class=\"pill-dot\"></span>"
    let chipsHTML = pills.map { "<span class=\"chip\">\($0)</span>" }.joined()

    return """
    <!doctype html>
    <html><head><meta charset="utf-8"><style>
      * { box-sizing: border-box; margin: 0; padding: 0; }
      html, body {
        width: 1920px; height: 1080px; overflow: hidden;
        font-family: -apple-system, "SF Pro Display", Roboto, sans-serif;
        -webkit-font-smoothing: antialiased;
        \(t.bg)
        color: \(textColor);
        display: flex; align-items: center; padding: 0 76px; gap: 52px;
      }
      .left {
        flex: 0 0 600px; display: flex; flex-direction: column; align-items: flex-start;
      }
      .eyebrow {
        display: inline-flex; align-items: center; gap: 11px;
        padding: 10px 20px; border-radius: 999px;
        background: \(pillBg); border: 1.5px solid \(pillBorder); color: \(pillText);
        font-size: 19px; font-weight: 700; letter-spacing: 0.085em; margin-bottom: 28px;
      }
      .eyebrow-logo { width: 26px; height: 26px; border-radius: 6px; display: block; }
      .pill-dot { width: 9px; height: 9px; border-radius: 50%; background: \(t.isLight ? "#2458F5" : "#60A5FA"); }
      h1 {
        font-size: 80px; line-height: 1.05; font-weight: 760; letter-spacing: -0.036em;
        color: \(textColor); margin-bottom: 22px;
      }
      .sub {
        font-size: 27px; line-height: 1.38; color: \(subColor); margin-bottom: 34px; max-width: 600px;
      }
      .chips { display: flex; flex-wrap: wrap; gap: 12px; }
      .chip {
        padding: 12px 22px; border-radius: 999px;
        background: \(chipBg); border: 1.5px solid \(chipBorder); color: \(chipText);
        font-size: 21px; font-weight: 600;
      }
      .right {
        flex: 1; display: flex; align-items: center; justify-content: center; position: relative;
      }
      .tab-frame {
        width: 1080px; max-width: 100%; padding: 10px; border-radius: 36px;
        background: linear-gradient(145deg, #5B6170 0%, #282C36 30%, #444A59 60%, #1F232C 100%);
        box-shadow: 0 42px 110px rgba(0,0,0,0.75), 0 0 120px rgba(36,88,245,0.22), inset 0 0 0 1.5px rgba(255,255,255,0.24);
      }
      .tab-inner {
        padding: 14px; border-radius: 28px; background: #060709;
      }
      .tab-inner img {
        display: block; width: 100%; height: auto; border-radius: 16px;
      }
      .phone-pair {
        display: flex; align-items: flex-start; gap: 36px; margin-top: 40px;
      }
      .mini-phone {
        width: 440px; padding: 8px; border-radius: 48px;
        background: linear-gradient(145deg, #5F6676 0%, #2B303B 30%, #495060 60%, #212530 100%);
        box-shadow: 0 34px 86px rgba(0,0,0,0.72), inset 0 0 0 1.5px rgba(255,255,255,0.24);
      }
      .mini-phone.light {
        background: linear-gradient(145deg, #E8ECF4 0%, #C5CCD8 30%, #DDE3EE 60%, #B3BCCB 100%);
        box-shadow: 0 30px 76px rgba(15,28,64,0.24), inset 0 0 0 1.5px rgba(255,255,255,0.78);
      }
      .mini-inner { padding: 10px; border-radius: 41px; background: #050608; }
      .mini-inner img { display: block; width: 100%; height: auto; border-radius: 32px; }
    </style></head>
    <body>
      <div class="left">
        <div class="eyebrow">\(iconHTML)<span>\(eyebrow)</span></div>
        <h1>\(line1)<br>\(line2)</h1>
        <p class="sub">\(subhead)</p>
        <div class="chips">\(chipsHTML)</div>
      </div>
      <div class="right">\(rightHTML)</div>
    </body></html>
    """
}

let featureGraphicHTML = """
<!doctype html>
<html><head><meta charset="utf-8"><style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 1024px; height: 500px; overflow: hidden;
    font-family: -apple-system, "SF Pro Display", Roboto, sans-serif;
    -webkit-font-smoothing: antialiased;
    background:
      radial-gradient(85% 110% at 72% 52%, rgba(36, 88, 245, 0.36) 0%, rgba(36, 88, 245, 0.08) 52%, transparent 78%),
      radial-gradient(70% 90% at 12% 15%, rgba(56, 114, 255, 0.24) 0%, transparent 65%),
      linear-gradient(135deg, #050812 0%, #091024 52%, #05070F 100%);
    color: #F5F7FC;
    display: flex; align-items: center; position: relative;
  }
  .left {
    width: 490px; padding-left: 54px; z-index: 2;
    display: flex; flex-direction: column; align-items: flex-start;
  }
  .brand {
    display: flex; align-items: center; gap: 16px; margin-bottom: 20px;
  }
  .brand svg {
    width: 56px; height: 56px; border-radius: 14px;
    box-shadow: 0 10px 28px rgba(36, 88, 245, 0.55);
  }
  .brand span {
    font-size: 40px; font-weight: 760; letter-spacing: -0.03em; color: #FFFFFF;
  }
  h1 {
    font-size: 46px; line-height: 1.08; font-weight: 760; letter-spacing: -0.032em;
    color: #FFFFFF; margin-bottom: 14px;
  }
  .sub {
    font-size: 18px; line-height: 1.4; color: rgba(215, 226, 248, 0.78); margin-bottom: 22px;
  }
  .pills {
    display: flex; gap: 8px; flex-wrap: wrap;
  }
  .pill {
    padding: 6px 13px; border-radius: 999px;
    background: rgba(255,255,255,0.08); border: 1px solid rgba(255,255,255,0.16);
    color: #B4CEFF; font-size: 12.5px; font-weight: 700; letter-spacing: 0.05em;
  }
  .right {
    position: absolute; right: 26px; top: 34px; width: 490px; height: 432px;
  }
  .fg-tv {
    position: absolute; right: 0; top: 22px; width: 416px; padding: 6px; border-radius: 18px;
    background: linear-gradient(145deg, #565D6D 0%, #222630 50%, #3E4452 100%);
    box-shadow: 0 26px 64px rgba(0,0,0,0.75), inset 0 0 0 1px rgba(255,255,255,0.22);
  }
  .fg-tv-in {
    border-radius: 13px; overflow: hidden; background: #050608;
  }
  .fg-tv-in img { display: block; width: 100%; height: 248px; object-fit: cover; }
  .fg-phone {
    position: absolute; left: 8px; bottom: -44px; width: 196px; padding: 5px; border-radius: 30px;
    background: linear-gradient(145deg, #687082 0%, #272B35 45%, #4A5162 100%);
    box-shadow: 0 24px 60px rgba(0,0,0,0.85), inset 0 0 0 1px rgba(255,255,255,0.28);
  }
  .fg-phone-in { padding: 6px; border-radius: 26px; background: #050608; }
  .fg-phone-in img { display: block; width: 100%; height: auto; border-radius: 20px; }
</style></head>
<body>
  <div class="left">
    <div class="brand">
      \(logoSVG)
      <span>remoteman</span>
    </div>
    <h1>Your computers,<br>on every screen.</h1>
    <p class="sub">Mac, Windows &amp; Linux on your phone, tablet, and Android TV.</p>
    <div class="pills">
      <span class="pill">DIRECT · TLS 1.3 QUIC</span>
      <span class="pill">10-BIT AV1 &amp; HEVC</span>
      <span class="pill">NO ACCOUNTS</span>
    </div>
  </div>
  <div class="right">
    <div class="fg-tv"><div class="fg-tv-in"><img src="\(uriDesktop)" alt="" /></div></div>
    <div class="fg-phone"><div class="fg-phone-in"><img src="\(uriPhoneComp)" alt="" /></div></div>
  </div>
</body></html>
"""

let assets: [PlayAsset] = [
    // MARK: Feature Graphic (1024 x 500)
    PlayAsset(outPath: "\(playDir)/feature-graphic-1024x500.png", width: 1024, height: 500, html: featureGraphicHTML),

    // MARK: Phone Screenshots (1080 x 1920, exact 9:16)
    PlayAsset(
        outPath: "\(playDir)/screenshots/phone/01-computers.png", width: 1080, height: 1920,
        html: phonePage(
            theme: "dark-blue", eyebrow: "DIRECT · TLS 1.3 QUIC", showLogo: true,
            line1: "Your computers,", line2: "one tap away.",
            subhead: "Stream Mac, Windows & Linux directly — no accounts, no relay.",
            body: """
            <div class="stage">
              <div class="android-portrait">
                <div class="btn-r1"></div><div class="btn-r2"></div>
                <div class="android-inner">
                  <img src="\(uriPhoneComp)" alt="" />
                  <div class="punch-hole"></div>
                </div>
              </div>
            </div>
            """
        )
    ),
    PlayAsset(
        outPath: "\(playDir)/screenshots/phone/02-desktop.png", width: 1080, height: 1920,
        html: phonePage(
            theme: "dark-emerald", eyebrow: "AV1 · HEVC · 10-BIT COLOR", showLogo: false,
            line1: "Full desktop,", line2: "in your pocket.",
            subhead: "Hardware-decoded up to 240 Hz with razor-sharp text.",
            body: """
            <div class="stage" style="margin-top: 66px; gap: 42px;">
              <div class="android-land">
                <div class="android-land-inner">
                  <img src="\(uriDesktop)" alt="" />
                  <div class="punch-left"></div>
                </div>
              </div>
              <div class="spec-grid">
                <div class="spec-card"><div class="spec-val">10-bit</div><div class="spec-lbl">AV1 &amp; HEVC HDR</div></div>
                <div class="spec-card"><div class="spec-val">240 Hz</div><div class="spec-lbl">Fluid Motion</div></div>
                <div class="spec-card"><div class="spec-val">Direct</div><div class="spec-lbl">TLS 1.3 QUIC</div></div>
              </div>
              <div class="pill-strip">
                <div class="fpill">Trackpad Mode</div>
                <div class="fpill">Mouse Capture</div>
                <div class="fpill">Gamepad Rumble</div>
                <div class="fpill">Sound</div>
                <div class="fpill">QR Pairing</div>
                <div class="fpill">Wake-on-LAN</div>
              </div>
              <div class="pfoot"><span class="fdot"></span>No accounts · No cloud servers · Zero data collected</div>
            </div>
            """
        )
    ),
    PlayAsset(
        outPath: "\(playDir)/screenshots/phone/03-controls.png", width: 1080, height: 1920,
        html: phonePage(
            theme: "light-pearl", eyebrow: "TRACKPAD · MOUSE · GAMEPADS", showLogo: false,
            line1: "Built for touch,", line2: "mouse & pads.",
            subhead: "Trackpad gestures, pointer capture, and dual-motor rumble.",
            body: """
            <div class="stage">
              <div class="android-portrait silver">
                <div class="btn-r1"></div><div class="btn-r2"></div>
                <div class="android-inner">
                  <img src="\(uriPhoneSettings)" alt="" />
                  <div class="punch-hole"></div>
                </div>
              </div>
            </div>
            """
        )
    ),
    PlayAsset(
        outPath: "\(playDir)/screenshots/phone/04-android-tv.png", width: 1080, height: 1920,
        html: phonePage(
            theme: "dark-tv", eyebrow: "ANDROID TV · D-PAD & GAMEPAD", showLogo: false,
            line1: "Play & work on", line2: "the big screen.",
            subhead: "Native Android TV interface built for remotes and controllers.",
            body: """
            <div class="stage" style="margin-top: 64px; gap: 44px;">
              <div class="tv-wrap">
                <div class="tv-frame"><div class="tv-inner"><img src="\(uriTvComp)" alt="" /></div></div>
                <div class="tv-stand"></div>
              </div>
              <div class="spec-grid">
                <div class="spec-card"><div class="spec-val">D-Pad</div><div class="spec-lbl">TV Remote Ready</div></div>
                <div class="spec-card"><div class="spec-val">Rumble</div><div class="spec-lbl">Xbox &amp; PS Pads</div></div>
                <div class="spec-card"><div class="spec-val">4K</div><div class="spec-lbl">Hardware Decode</div></div>
              </div>
              <div class="direct-card">
                <div class="dnode"><div class="dbadge">Android TV</div><div class="dsub">Phone · Tablet · TV</div></div>
                <div class="dlink"><div class="dproto">TLS 1.3 · QUIC</div><div class="dline"></div><div class="dhint">End-to-end encrypted</div></div>
                <div class="dnode"><div class="dbadge">Your Computer</div><div class="dsub">Mac · Windows · Linux</div></div>
              </div>
              <div class="pfoot"><span class="fdot"></span>Free host for Mac, Windows &amp; Linux at remoteman.ruxn.com</div>
            </div>
            """
        )
    ),
    PlayAsset(
        outPath: "\(playDir)/screenshots/phone/05-privacy.png", width: 1080, height: 1920,
        html: phonePage(
            theme: "dark-cobalt", eyebrow: "HARDWARE CODECS · ZERO TRACKING", showLogo: false,
            line1: "Private by design.", line2: "Fast everywhere.",
            subhead: "10-bit hardware decode with zero analytics and zero cloud relay.",
            body: """
            <div class="stage" style="margin-top: 64px; gap: 44px;">
              <div class="tv-wrap">
                <div class="tv-frame"><div class="tv-inner"><img src="\(uriTvSettings)" alt="" /></div></div>
                <div class="tv-stand"></div>
              </div>
              <div class="spec-grid">
                <div class="spec-card"><div class="spec-val">0</div><div class="spec-lbl">Data Collected</div></div>
                <div class="spec-card"><div class="spec-val">AV1</div><div class="spec-lbl">Low-Latency HW</div></div>
                <div class="spec-card"><div class="spec-val">Personal</div><div class="spec-lbl">Use License</div></div>
              </div>
              <div class="pill-strip">
                <div class="fpill">Pinned Certificates</div>
                <div class="fpill">End-to-End TLS 1.3</div>
                <div class="fpill">LAN &amp; VPN Ready</div>
                <div class="fpill">No Sign-In</div>
              </div>
              <div class="pfoot"><span class="fdot"></span>Everything stays directly between your own devices</div>
            </div>
            """
        )
    ),

    // MARK: Tablet 10" Screenshots (1920 x 1080, exact 16:9 landscape)
    PlayAsset(
        outPath: "\(playDir)/screenshots/tablet-10/01-desktop.png", width: 1920, height: 1080,
        html: tabletPage(
            theme: "dark-blue", eyebrow: "DIRECT · TLS 1.3 QUIC", showLogo: true,
            line1: "Your desktop,", line2: "on any screen.",
            subhead: "Stream Mac, Windows & Linux to your Android tablet at full clarity with hardware AV1 and HEVC decoding.",
            pills: ["10-bit AV1 & HEVC", "Up to 240 Hz", "No Accounts", "Direct QUIC"],
            rightHTML: "<div class=\"tab-frame\"><div class=\"tab-inner\"><img src=\"\(uriDesktopWin)\" alt=\"\" /></div></div>"
        )
    ),
    PlayAsset(
        outPath: "\(playDir)/screenshots/tablet-10/02-computers.png", width: 1920, height: 1080,
        html: tabletPage(
            theme: "light-pearl", eyebrow: "MAC · WINDOWS · LINUX", showLogo: false,
            line1: "Every computer,", line2: "one tap away.",
            subhead: "Pair once by QR code. Wake sleeping computers, connect over LAN or VPN, and jump right back in.",
            pills: ["QR Pairing", "Wake-on-LAN", "Trackpad Mode", "Controller Rumble"],
            rightHTML: """
            <div class="phone-pair">
              <div class="mini-phone light"><div class="mini-inner"><img src="\(uriPhoneComp)" alt="" /></div></div>
              <div class="mini-phone light" style="margin-top: 72px;"><div class="mini-inner"><img src="\(uriPhoneSettings)" alt="" /></div></div>
            </div>
            """
        )
    ),
    PlayAsset(
        outPath: "\(playDir)/screenshots/tablet-10/03-android-tv.png", width: 1920, height: 1080,
        html: tabletPage(
            theme: "dark-cobalt", eyebrow: "PHONE · TABLET · ANDROID TV", showLogo: false,
            line1: "One app for", line2: "every screen.",
            subhead: "Native Android TV experience with D-pad navigation, Bluetooth gamepads, dual-motor rumble, and zero data collected.",
            pills: ["Android TV Ready", "Xbox & PlayStation Pads", "Relative Mouse", "Zero Tracking"],
            rightHTML: "<div class=\"tab-frame\"><div class=\"tab-inner\"><img src=\"\(uriTvComp)\" alt=\"\" /></div></div>"
        )
    ),
]

func writeOpaquePNG(_ cgImage: CGImage, width: Int, height: Int, to path: String) throws {
    let cs = CGColorSpace(name: CGColorSpace.sRGB)!
    guard let ctx = CGContext(
        data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
        space: cs, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
    ) else { throw NSError(domain: "render", code: 1) }
    ctx.interpolationQuality = .high
    ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
    guard let outImg = ctx.makeImage() else { throw NSError(domain: "render", code: 2) }
    let url = URL(fileURLWithPath: path)
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
        throw NSError(domain: "render", code: 3)
    }
    CGImageDestinationAddImage(dest, outImg, nil)
    guard CGImageDestinationFinalize(dest) else { throw NSError(domain: "render", code: 4) }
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
        guard index < assets.count else {
            print("Done rendering \(assets.count) Google Play assets.")
            NSApp.terminate(nil)
            return
        }
        let a = assets[index]
        let rect = NSRect(x: -5000, y: -5000, width: a.width, height: a.height)
        let w = NSWindow(contentRect: rect, styleMask: [.borderless], backing: .buffered, defer: false)
        let wv = WKWebView(frame: NSRect(x: 0, y: 0, width: a.width, height: a.height), configuration: WKWebViewConfiguration())
        wv.navigationDelegate = self
        w.contentView = wv
        self.window = w
        self.webView = wv
        wv.loadHTMLString(a.html, baseURL: nil)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let a = assets[index]
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
            let cfg = WKSnapshotConfiguration()
            cfg.rect = CGRect(x: 0, y: 0, width: a.width, height: a.height)
            cfg.snapshotWidth = NSNumber(value: a.width)
            webView.takeSnapshot(with: cfg) { image, error in
                if let error {
                    fputs("Snapshot error: \(error)\n", stderr)
                    exit(1)
                }
                guard let image, let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
                    fputs("No CGImage\n", stderr)
                    exit(1)
                }
                do {
                    try writeOpaquePNG(cg, width: a.width, height: a.height, to: a.outPath)
                    print("Rendered \(a.outPath) (\(a.width)x\(a.height))")
                } catch {
                    fputs("Write error: \(error)\n", stderr)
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
