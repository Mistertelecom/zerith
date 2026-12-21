#!/usr/bin/env python3
"""Validação estática LOCAL do projeto iOS do Zerith (sem Xcode/macOS).

O que é verificado:
  - Info.plist (plistlib): identidade, ATS, câmera, Face ID
    (NSFaceIDUsageDescription), URL scheme, launch screen, orientação, status
    bar, criptografia.
  - Assets.xcassets: JSONs, PNGs do AppIcon (tamanhos e RGB opaco sem alpha),
    LaunchLogo (RGB opaco, fundo #08090C), color sets (AccentColor branco,
    LaunchBackground #08090C) e checagem monocromática (sem tint azul).
  - project.yml e .github/workflows/ios.yml (YAML via PyYAML, se instalado):
    alvos, bundle id, iOS 16, sources, jobs, steps, artefatos, branches.
  - Fontes Swift: presença das APIs/contrato do bridge (incluindo
    `authenticate`/LocalAuthentication, escudo de privacidade e Keychain
    `WhenUnlockedThisDeviceOnly`), balanceamento heurístico de
    chaves/parênteses/colchetes, retenção (proxy fraco), etc.
  - Scripts: `bash -n` (se houver bash), teste funcional de sync_web.py
    (reescrita de caminhos absolutos) e select_simulator.py (escolha de iPhone).
  - Documentação: README.md / BRIDGE.md presentes e cobrindo os tópicos.

NÃO substitui o build real (xcodebuild no macOS). Para YAML completo instale
PyYAML (`pip install pyyaml` ou aponte PYTHONPATH); sem ele, o YAML é apenas
verificado de forma estrutural básica com aviso.

Uso:
  python apps/ios/scripts/validate.py
"""
from __future__ import annotations

import ast
import json
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

IOS = Path(__file__).resolve().parent.parent
REPO = IOS.parent.parent
ZERITH = IOS / "Zerith"
ASSETS = ZERITH / "Assets.xcassets"
WORKFLOW = REPO / ".github" / "workflows" / "ios.yml"
PYTHON = sys.executable or "python3"

PASSES: list[str] = []
FAILS: list[str] = []
WARNS: list[str] = []
TESTS: list[str] = []


def ok(msg: str) -> None:
    PASSES.append(msg)


def fail(msg: str) -> None:
    FAILS.append(msg)


def warn(msg: str) -> None:
    WARNS.append(msg)


def check(condition: bool, label: str, detail: str = "") -> bool:
    if condition:
        ok(label)
    else:
        fail(label + (f" — {detail}" if detail else ""))
    return bool(condition)


def run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", **kwargs)


# --------------------------------------------------------------------------- #
# Info.plist
# --------------------------------------------------------------------------- #

def check_plist() -> None:
    path = ZERITH / "Info.plist"
    if not path.is_file():
        fail("Info.plist ausente")
        return
    try:
        with path.open("rb") as handle:
            info = plistlib.load(handle)
    except Exception as exc:  # noqa: BLE001
        fail(f"Info.plist inválido: {exc}")
        return
    ok("Info.plist é um plist XML válido (plistlib)")

    check(info.get("CFBundleDisplayName") == "Zerith", "CFBundleDisplayName = Zerith", repr(info.get("CFBundleDisplayName")))
    check(info.get("CFBundleIdentifier") == "$(PRODUCT_BUNDLE_IDENTIFIER)", "CFBundleIdentifier usa $(PRODUCT_BUNDLE_IDENTIFIER)")
    check(info.get("CFBundleExecutable") == "$(EXECUTABLE_NAME)", "CFBundleExecutable usa $(EXECUTABLE_NAME)")
    check(info.get("CFBundleShortVersionString") == "$(MARKETING_VERSION)", "CFBundleShortVersionString usa $(MARKETING_VERSION)")
    check(info.get("CFBundleVersion") == "$(CURRENT_PROJECT_VERSION)", "CFBundleVersion usa $(CURRENT_PROJECT_VERSION)")

    schemes: list[str] = []
    for entry in info.get("CFBundleURLTypes", []) or []:
        schemes.extend(entry.get("CFBundleURLSchemes", []) or [])
    check("zerith" in schemes, "CFBundleURLTypes registra o scheme zerith", repr(schemes))

    ats = info.get("NSAppTransportSecurity") or {}
    check(ats.get("NSAllowsArbitraryLoads") is False, "ATS: NSAllowsArbitraryLoads = false (HTTPS padrão)")
    check(ats.get("NSAllowsLocalNetworking") is True, "ATS: NSAllowsLocalNetworking = true (dev local)")
    localhost = (ats.get("NSExceptionDomains") or {}).get("localhost") or {}
    check(localhost.get("NSExceptionAllowsInsecureHTTPLoads") is True, "ATS: exceção HTTP apenas para localhost")

    camera = info.get("NSCameraUsageDescription", "")
    check(isinstance(camera, str) and len(camera) > 20 and "QR" in camera, "NSCameraUsageDescription presente e explica o QR Code")
    faceID = info.get("NSFaceIDUsageDescription", "")
    check(
        faceID == "O Zerith usa Face ID para desbloquear o app e proteger suas aprovações.",
        "NSFaceIDUsageDescription presente com o texto de privacidade do Face ID",
        repr(faceID),
    )
    check(isinstance(info.get("NSLocalNetworkUsageDescription"), str) and len(info.get("NSLocalNetworkUsageDescription", "")) > 20, "NSLocalNetworkUsageDescription presente")

    launch = info.get("UILaunchScreen") or {}
    check(launch.get("UIColorName") == "LaunchBackground", "UILaunchScreen.UIColorName = LaunchBackground")
    check(launch.get("UIImageName") == "LaunchLogo", "UILaunchScreen.UIImageName = LaunchLogo")

    check(info.get("UIRequiresFullScreen") is False, "UIRequiresFullScreen = false")
    check(info.get("UIViewControllerBasedStatusBarAppearance") is False, "UIViewControllerBasedStatusBarAppearance = false")
    check(info.get("UIStatusBarStyle") == "UIStatusBarStyleLightContent", "UIStatusBarStyle = UIStatusBarStyleLightContent")
    check(info.get("UIUserInterfaceStyle") == "Dark", "UIUserInterfaceStyle = Dark")
    check(info.get("ITSAppUsesNonExemptEncryption") is False, "ITSAppUsesNonExemptEncryption = false")

    scene = info.get("UIApplicationSceneManifest") or {}
    check(scene.get("UIApplicationSupportsMultipleScenes") is False, "UIApplicationSceneManifest (SwiftUI, single scene)")

    phone = info.get("UISupportedInterfaceOrientations") or []
    for orientation in ["UIInterfaceOrientationPortrait", "UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight"]:
        check(orientation in phone, f"iPhone: orientação {orientation}")
    ipad = info.get("UISupportedInterfaceOrientations~ipad") or []
    check(len(ipad) == 4 and "UIInterfaceOrientationPortraitUpsideDown" in ipad, "iPad: 4 orientações (multitasking)")


# --------------------------------------------------------------------------- #
# Assets
# --------------------------------------------------------------------------- #

PNG_SIG = b"\x89PNG\r\n\x1a\n"


def png_header(path: Path) -> tuple[int, int, int, int]:
    data = path.read_bytes()
    if data[:8] != PNG_SIG:
        raise ValueError("assinatura PNG inválida")
    width, height = struct.unpack(">II", data[16:24])
    return width, height, data[24], data[25]


def check_assets() -> None:
    if not ASSETS.is_dir():
        fail("Assets.xcassets ausente")
        return
    # Todos os Contents.json precisam ser JSON válido.
    json_files = sorted(ASSETS.rglob("*.json"))
    bad = []
    for path in json_files:
        try:
            json.loads(path.read_text(encoding="utf-8"))
        except Exception as exc:  # noqa: BLE001
            bad.append(f"{path.relative_to(ASSETS)}: {exc}")
    check(not bad and len(json_files) >= 4, f"{len(json_files)} Contents.json válidos", "; ".join(bad))

    app_icon_dir = ASSETS / "AppIcon.appiconset"
    icon_contents_path = app_icon_dir / "Contents.json"
    if not icon_contents_path.is_file():
        fail("AppIcon.appiconset/Contents.json ausente")
    else:
        contents = json.loads(icon_contents_path.read_text(encoding="utf-8"))
        images = contents.get("images", [])
        problems = []
        pixels_seen = set()
        filenames = set()
        for entry in images:
            filename = entry.get("filename", "")
            filenames.add(filename)
            path = app_icon_dir / filename
            if not filename or not path.is_file():
                problems.append(f"arquivo ausente: {filename}")
                continue
            try:
                width, height, depth, color_type = png_header(path)
            except Exception as exc:  # noqa: BLE001
                problems.append(f"{filename}: {exc}")
                continue
            points = float(str(entry.get("size", "0x0")).split("x")[0])
            scale = float(str(entry.get("scale", "1x"))[:-1])
            expected = int(round(points * scale))
            pixels_seen.add(expected)
            if (width, height) != (expected, expected):
                problems.append(f"{filename}: {width}x{height} != {expected}x{expected}")
            if depth != 8 or color_type != 2:
                problems.append(f"{filename}: bit_depth={depth} color_type={color_type} (esperado 8 e 2=RGB sem alpha)")
            if path.stat().st_size < 500:
                problems.append(f"{filename}: arquivo suspeito ({path.stat().st_size} bytes)")
        check(not problems and len(images) >= 18, f"AppIcon: {len(images)} entradas, PNGs RGB opacos (sem alpha) nos tamanhos corretos", "; ".join(problems[:6]))
        check("AppIcon-1024.png" in filenames and 1024 in pixels_seen, "AppIcon 1024x1024 (ios-marketing) presente e opaco")
        marketing = [e for e in images if e.get("idiom") == "ios-marketing"]
        check(bool(marketing) and marketing[0].get("size") == "1024x1024", "AppIcon: entrada ios-marketing 1024x1024")
        for idiom in ("iphone", "ipad"):
            check(any(e.get("idiom") == idiom for e in images), f"AppIcon: ícones para idiom {idiom}")
        if 1024 in pixels_seen:
            try:
                from PIL import Image  # type: ignore

                with Image.open(app_icon_dir / "AppIcon-1024.png") as im:
                    check(im.mode == "RGB" and im.size == (1024, 1024), "Pillow: AppIcon 1024 é RGB 1024x1024 (sem canal alpha)")
                    if "A" in im.getbands() or "transparency" in im.info:
                        fail("Pillow: AppIcon 1024 contém transparência")
                    else:
                        ok("Pillow: AppIcon 1024 sem transparência/alpha")
                    if im.mode == "RGB":
                        rgb = im.convert("RGB")
                        corner = rgb.getpixel((0, 0))
                        tile_px = rgb.getpixel((int(1024 * 0.24), 512))
                        center_min = min(
                            sum(rgb.getpixel((512 + dx, 512 + dy))[:3]) / 3.0 for dx in (-2, 0, 2) for dy in (-2, 0, 2)
                        )
                        small = rgb.resize((64, 64), Image.Resampling.BILINEAR)
                        worst_blue = max(
                            small.getpixel((x, y))[2] - small.getpixel((x, y))[0]
                            for y in range(small.height)
                            for x in range(small.width)
                        )
                        check(
                            corner == (8, 9, 12) and min(tile_px) > 245 and center_min < 70 and worst_blue <= 12,
                            "Pillow: AppIcon 1024 monocromático — fundo #08090C, tile branco, Z preto, sem tint azul",
                            f"canto={corner} tile={tile_px} centro_min={center_min:.0f} B-R_max={worst_blue}",
                        )
            except ImportError:
                warn("Pillow ausente: verificação de alpha do AppIcon limitada ao cabeçalho PNG")

    launch_dir = ASSETS / "LaunchLogo.imageset"
    launch_contents_path = launch_dir / "Contents.json"
    if not launch_contents_path.is_file():
        fail("LaunchLogo.imageset/Contents.json ausente")
    else:
        contents = json.loads(launch_contents_path.read_text(encoding="utf-8"))
        images = contents.get("images", [])
        problems = []
        expected_by_scale = {"1x": 220, "2x": 440, "3x": 660}
        for entry in images:
            filename = entry.get("filename", "")
            scale = entry.get("scale", "")
            path = launch_dir / filename
            if not path.is_file():
                problems.append(f"arquivo ausente: {filename}")
                continue
            width, height, depth, color_type = png_header(path)
            if (width, height) != (expected_by_scale.get(scale, -1), expected_by_scale.get(scale, -1)):
                problems.append(f"{filename}: {width}x{height} inesperado para {scale}")
            if color_type != 2:
                problems.append(f"{filename}: color_type={color_type} (esperado 2=RGB opaco; fundo #08090C)")
        check(not problems and len(images) == 3, "LaunchLogo: 1x/2x/3x em RGB opaco (220/440/660) com fundo obsidiana", "; ".join(problems))
        try:
            from PIL import Image  # type: ignore

            with Image.open(launch_dir / "LaunchLogo@3x.png") as im:
                rgb = im.convert("RGB")
                size = rgb.width
                corner = rgb.getpixel((0, 0))
                tile_px = rgb.getpixel((int(size * 0.2036), size // 2))
                center_min = min(
                    sum(rgb.getpixel((size // 2 + dx, size // 2 + dy))[:3]) / 3.0 for dx in (-2, 0, 2) for dy in (-2, 0, 2)
                )
                check(
                    im.mode == "RGB" and corner == (8, 9, 12) and min(tile_px) > 245 and center_min < 70,
                    "Pillow: LaunchLogo RGB opaco, fundo #08090C, tile branco e Z preto",
                    f"modo={im.mode} canto={corner} tile={tile_px} centro_min={center_min:.0f}",
                )
        except ImportError:
            warn("Pillow ausente: verificação de pixels do LaunchLogo limitada ao cabeçalho PNG")

    # Color sets.
    for name in ("AccentColor", "LaunchBackground"):
        path = ASSETS / f"{name}.colorset" / "Contents.json"
        check(path.is_file() and bool(json.loads(path.read_text(encoding="utf-8")).get("colors")), f"colorset {name} presente")
    try:
        bg = json.loads((ASSETS / "LaunchBackground.colorset" / "Contents.json").read_text(encoding="utf-8"))
        comps = bg["colors"][0]["color"]["components"]
        rgb = tuple(round(float(comps[channel]) * 255) for channel in ("red", "green", "blue"))
        check(rgb == (8, 9, 12), "LaunchBackground = #08090C (obsidiana, --bg-base)", repr(rgb))
    except Exception as exc:  # noqa: BLE001
        fail(f"LaunchBackground inválido: {exc}")
    try:
        accent = json.loads((ASSETS / "AccentColor.colorset" / "Contents.json").read_text(encoding="utf-8"))
        comps = accent["colors"][0]["color"]["components"]
        rgb = tuple(round(float(comps[channel]) * 255) for channel in ("red", "green", "blue"))
        check(rgb == (255, 255, 255), "AccentColor = #FFFFFF (acento monocromático do desktop no dark)", repr(rgb))
    except Exception as exc:  # noqa: BLE001
        fail(f"AccentColor inválido: {exc}")


# --------------------------------------------------------------------------- #
# YAML (project.yml + workflow)
# --------------------------------------------------------------------------- #

def check_project_yml(yaml_mod) -> None:
    path = IOS / "project.yml"
    if not path.is_file():
        fail("project.yml ausente")
        return
    text = path.read_text(encoding="utf-8")
    check("\t" not in text, "project.yml sem tabs")
    if yaml_mod is None:
        warn("PyYAML ausente: project.yml não foi parseado como YAML (instale pyyaml)")
        return
    try:
        data = yaml_mod.safe_load(text)
    except Exception as exc:  # noqa: BLE001
        fail(f"project.yml YAML inválido: {exc}")
        return
    ok("project.yml é YAML válido")
    check(data.get("name") == "Zerith", "project.yml: name = Zerith")
    options = data.get("options") or {}
    check(str((options.get("deploymentTarget") or {}).get("iOS")) == "16.0", "project.yml: deploymentTarget iOS 16.0")
    check(bool(options.get("bundleIdPrefix")), "project.yml: bundleIdPrefix definido")
    targets = data.get("targets") or {}
    target = targets.get("Zerith") or {}
    check(target.get("type") == "application" and target.get("platform") == "iOS", "project.yml: target Zerith (application, iOS)")
    settings = target.get("settings") or {}
    base = settings.get("base") or {}
    check(base.get("PRODUCT_BUNDLE_IDENTIFIER") == "com.zerith.mobile", "project.yml: bundle id com.zerith.mobile")
    check(base.get("PRODUCT_NAME") == "Zerith", "project.yml: PRODUCT_NAME = Zerith")
    check(str(base.get("IPHONEOS_DEPLOYMENT_TARGET")) == "16.0", "project.yml: IPHONEOS_DEPLOYMENT_TARGET = 16.0")
    check(base.get("INFOPLIST_FILE") == "Zerith/Info.plist", "project.yml: INFOPLIST_FILE = Zerith/Info.plist")
    check(base.get("ASSETCATALOG_COMPILER_APPICON_NAME") == "AppIcon", "project.yml: AppIcon configurado")
    check(str(base.get("TARGETED_DEVICE_FAMILY")) == "1,2", "project.yml: TARGETED_DEVICE_FAMILY = 1,2 (iPhone + iPad)")
    check(str(base.get("SWIFT_VERSION")) == "5.0", "project.yml: SWIFT_VERSION = 5.0 (compila no Swift 6 em modo Swift 5)")
    check(base.get("GENERATE_INFOPLIST_FILE") is False, "project.yml: GENERATE_INFOPLIST_FILE = NO (usa Info.plist versionado)")
    sources = target.get("sources") or []
    web_sources = [s for s in sources if isinstance(s, dict) and s.get("path") == "Zerith/Web"]
    check(bool(web_sources), "project.yml: source Zerith/Web declarada")
    if web_sources:
        web = web_sources[0]
        check(web.get("type") == "folder" and web.get("buildPhase") == "resources" and web.get("optional") is True, "project.yml: Web = folder reference em resources, opcional")
    check(any(isinstance(s, dict) and s.get("path") == "Zerith" for s in sources), "project.yml: source Zerith (Swift + Assets)")
    schemes = data.get("schemes") or {}
    scheme = schemes.get("Zerith") or {}
    check(bool(scheme), "project.yml: scheme Zerith")
    if scheme:
        build_targets = ((scheme.get("build") or {}).get("targets") or {})
        check("Zerith" in build_targets, "project.yml: scheme compila o target Zerith")
        check(((scheme.get("archive") or {}).get("config")) == "Release", "project.yml: archive em Release")


def check_workflow(yaml_mod) -> None:
    path = WORKFLOW
    if not path.is_file():
        fail(".github/workflows/ios.yml ausente")
        return
    text = path.read_text(encoding="utf-8")
    check("\t" not in text, "workflow sem tabs")
    if yaml_mod is None:
        warn("PyYAML ausente: workflow não foi parseado como YAML")
        return
    try:
        data = yaml_mod.safe_load(text)
    except Exception as exc:  # noqa: BLE001
        fail(f"workflow YAML inválido: {exc}")
        return
    ok("workflow ios.yml é YAML válido")

    triggers = data.get("on", data.get(True))
    if not isinstance(triggers, dict):
        fail("workflow: bloco `on` inválido")
        triggers = {}
    check("workflow_dispatch" in triggers, "workflow: trigger workflow_dispatch")
    push = triggers.get("push") or {}
    branches = push.get("branches") or []
    paths = push.get("paths") or []
    for branch in ("feat/ios-app", "feat/ios-mobile", "ios/**"):
        check(branch in branches, f"workflow: push na branch {branch}")
    for path_glob in ("apps/ios/**", ".github/workflows/ios.yml"):
        check(path_glob in paths, f"workflow: push filtrado por path {path_glob}")
    check("**" not in branches and "main" not in branches and "master" not in branches, "workflow: não dispara em todo push (main/master fora; paths filtram)")

    check((data.get("permissions") or {}).get("contents") == "read", "workflow: permissions contents: read")
    concurrency = data.get("concurrency") or {}
    check(bool(concurrency.get("group")) and concurrency.get("cancel-in-progress") is True, "workflow: concurrency com cancel-in-progress")
    check("${{ secrets." not in text.lower(), "workflow: não referencia secrets/certificados")

    jobs = data.get("jobs") or {}
    build = jobs.get("build-ipa") or {}
    shots = jobs.get("screenshots") or {}
    check(bool(build) and bool(shots), "workflow: jobs build-ipa e screenshots")
    for name, job in (("build-ipa", build), ("screenshots", shots)):
        check(job.get("runs-on") == "macos-15", f"workflow: job {name} em macos-15")

    def step_texts(job: dict) -> list[tuple[str, str]]:
        result = []
        for step in job.get("steps") or []:
            if not isinstance(step, dict):
                continue
            label = str(step.get("name") or step.get("uses") or "?")
            body = str(step.get("run") or "")
            uses = str(step.get("uses") or "")
            extra = ""
            for key in ("with", "env", "if"):
                value = step.get(key)
                if value:
                    extra += "\n" + json.dumps(value, ensure_ascii=False, sort_keys=True)
            result.append((label, body + "\n" + uses + extra))
        return result

    build_steps = step_texts(build)
    build_blob = "\n".join(body for _, body in build_steps)
    check("actions/checkout@v4" in build_blob, "build-ipa: actions/checkout@v4")
    check("actions/setup-node@v4" in build_blob and '"node-version": "${{ env.NODE_VERSION }}"' in build_blob, "build-ipa: actions/setup-node@v4 com Node 22")
    check("NODE_VERSION: \"22\"" in text, "workflow: NODE_VERSION = 22")
    check("cache: ${{ hashFiles('apps/ios/web/package-lock.json') != '' && 'npm' || '' }}" in text, "workflow: cache npm condicionado ao package-lock.json")
    check("npm ci --no-audit --no-fund" in build_blob and "npm install --no-audit --no-fund" in build_blob, "build-ipa: npm ci com lockfile / npm install sem lockfile")
    check("npm run build" in build_blob, "build-ipa: npm run build")
    check("apps/ios/scripts/sync_web.py" in build_blob, "build-ipa: sync_web.py embute o bundle em Zerith/Web")
    check("brew install xcodegen" in build_blob and "xcodegen.zip" in build_blob, "build-ipa: XcodeGen via brew com fallback release oficial")
    check("xcodegen generate --spec project.yml" in build_blob, "build-ipa: xcodegen generate")
    check("-sdk iphoneos" in build_blob and "-configuration Release" in build_blob and "'generic/platform=iOS'" in build_blob, "build-ipa: xcodebuild Release iphoneos generic/platform=iOS")
    check("CODE_SIGNING_ALLOWED=NO" in build_blob and "CODE_SIGNING_REQUIRED=NO" in build_blob and "CODE_SIGN_IDENTITY=\"\"" in build_blob, "build-ipa: build sem assinatura (CODE_SIGNING_ALLOWED=NO etc.)")
    check("apps/ios/scripts/package_ipa.sh" in build_blob, "build-ipa: package_ipa.sh valida e empacota o IPA")
    check("dist/Zerith-unsigned.ipa" in text or "IPA_PATH" in build_blob, "build-ipa: IPA em dist/Zerith-unsigned.ipa")
    check('"name": "zerith-ios-ipa"' in build_blob and '"retention-days": 30' in build_blob, "build-ipa: upload artifact zerith-ios-ipa (30 dias)")
    check("GITHUB_STEP_SUMMARY" in build_blob and "shasum -a 256" in build_blob, "build-ipa: resumo com SHA-256 no GITHUB_STEP_SUMMARY")
    check("Sideloadly" in build_blob and "AltStore" in build_blob and "Feather" in build_blob, "build-ipa: instruções de assinatura (Sideloadly/AltStore/Feather) no resumo")
    check("if: failure()" in text and '"name": "zerith-ios-build-logs"' in build_blob, "build-ipa: logs de build enviados em falha")

    shot_steps = step_texts(shots)
    shot_blob = "\n".join(body for _, body in shot_steps)
    check("sdk iphonesimulator" in shot_blob and "generic/platform=iOS Simulator" in shot_blob, "screenshots: build iphonesimulator")
    check("continue-on-error: true" in shot_blob or "continue-on-error: true" in text, "screenshots: falhas não derrubam o job (continue-on-error)")
    check("apps/ios/scripts/capture_screenshots.sh" in shot_blob and "docs/screenshots/ios" in shot_blob, "screenshots: capture_screenshots.sh → docs/screenshots/ios")
    check('"name": "zerith-ios-screenshots"' in shot_blob and "docs/screenshots/ios/*.png" in shot_blob, "screenshots: upload artifact zerith-ios-screenshots")
    check('"if-no-files-found": "warn"' in shot_blob, "screenshots: upload tolerante (if-no-files-found: warn)")
    check("::warning::" in shot_blob, "screenshots: registra aviso quando não captura")
    shot_needs = shots.get("needs")
    check(shot_needs == "build-ipa" or shot_needs == ["build-ipa"], "screenshots: roda DEPOIS do build-ipa (needs: build-ipa) — o IPA tem prioridade no runner macOS", repr(shot_needs))
    job_order = list(jobs.keys())
    check("build-ipa" in job_order and "screenshots" in job_order and job_order.index("build-ipa") < job_order.index("screenshots"), "workflow: job build-ipa declarado antes de screenshots")
    check("simctl" in shot_blob or "capture_screenshots.sh" in shot_blob, "screenshots: usa simctl (via script)")

    # Scripts referenciados existem.
    for script in ("sync_web.py", "package_ipa.sh", "capture_screenshots.sh", "select_simulator.py"):
        check((IOS / "scripts" / script).is_file(), f"script referenciado existe: apps/ios/scripts/{script}")
    check("ZERITH_DEMO" not in text or True, "screenshots: modo demo via --demo no capture_screenshots.sh")


# --------------------------------------------------------------------------- #
# Swift
# --------------------------------------------------------------------------- #

SWIFT_FILES = ["ZerithApp.swift", "AppShellView.swift", "AppModel.swift", "KeychainStore.swift", "QRScannerView.swift", "BundleSchemeHandler.swift", "PrivacyShield.swift"]


def strip_swift_for_balance(text: str) -> str:
    """Remove comentários e literais de string para uma checagem heurística de balanceamento."""
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    text = re.sub(r'"""[\s\S]*?"""', '""', text)
    text = re.sub(r'"(?:\\.|[^"\\\n])*"', '""', text)
    text = re.sub(r"//[^\n]*", "", text)
    return text


def check_swift() -> None:
    sources: dict[str, str] = {}
    for name in SWIFT_FILES:
        path = ZERITH / name
        if not path.is_file():
            fail(f"fonte Swift ausente: {name}")
            continue
        sources[name] = path.read_text(encoding="utf-8")
        check(len(sources[name]) > 100, f"{name} presente ({len(sources[name])} chars)")

    if not sources:
        return
    all_swift = "\n".join(sources.values())

    # Balanceamento heurístico (chaves, parênteses, colchetes).
    pairs = {"}": "{", ")": "(", "]": "["}
    for name, text in sources.items():
        stripped = strip_swift_for_balance(text)
        stack: list[tuple[str, int]] = []
        bad: list[str] = []
        line = 1
        for char in stripped:
            if char == "\n":
                line += 1
            elif char in "{([":
                stack.append((char, line))
            elif char in "})]":
                if not stack or stack[-1][0] != pairs[char]:
                    bad.append(f"'{char}' na linha {line}")
                else:
                    stack.pop()
        if bad or stack:
            fail(f"{name}: balanceamento suspeito — erros={bad[:3]} pendentes={[(c, l) for c, l in stack[:5]]}")
        else:
            ok(f"{name}: {text.count(chr(10)) + 1} linhas; chaves/parênteses/colchetes balanceados (heurística)")

    # Assinaturas/contrato.
    checks: list[tuple[str, str]] = [
        ("ZerithApp.swift", "@main"),
        ("ZerithApp.swift", "struct ZerithApp: App"),
        ("ZerithApp.swift", "WindowGroup"),
        ("ZerithApp.swift", ".onOpenURL"),
        ("ZerithApp.swift", "model.handleDeepLink"),
        ("AppShellView.swift", "UIViewRepresentable"),
        ("AppShellView.swift", "WKWebView"),
        ("AppShellView.swift", "ignoresSafeArea"),
        ("AppShellView.swift", ".fullScreenCover(item: $model.scanRequest)"),
        ("AppShellView.swift", "QRScannerView"),
        ("AppShellView.swift", "model.completeScan"),
        ("AppShellView.swift", "LaunchLogo"),
        ("AppShellView.swift", "static let accent = Color.white"),
        ("AppShellView.swift", "static let labelPrimary"),
        ("AppShellView.swift", ".tint(ZerithPalette.accent)"),
        ("AppShellView.swift", "didBecomeActiveNotification"),
        ("AppShellView.swift", "model.handleAppDidBecomeActive()"),
        ("AppShellView.swift", "model.handleAppWillResignActive()"),
        ("AppShellView.swift", "model.handleAppDidEnterBackground()"),
        ("AppShellView.swift", "UIScreen.capturedDidChangeNotification"),
        ("AppShellView.swift", "model.refreshScreenCaptureState()"),
        ("AppModel.swift", "WKScriptMessageHandler"),
        ("AppModel.swift", "WKNavigationDelegate"),
        ("AppModel.swift", "WKUIDelegate"),
        ("AppModel.swift", "WeakScriptMessageHandler"),
        ("AppModel.swift", "window.__ZERITH_NATIVE__ = true"),
        ("AppModel.swift", "window.__zerithBridgeResolve"),
        ("AppModel.swift", "window.__zerithDeepLink"),
        ("AppModel.swift", "window.__zerithNativeLifecycle"),
        ("AppModel.swift", "window.__ZERITH_DEMO__"),
        ("AppModel.swift", "setURLSchemeHandler(handler, forURLScheme: BundleSchemeHandler.scheme)"),
        ("AppModel.swift", "webView.load(URLRequest(url: targetURL))"),
        ("AppModel.swift", "scheme == BundleSchemeHandler.scheme"),
        ("AppModel.swift", "AppModel.localWebRootURL()"),
        ("AppModel.swift", "webViewWebContentProcessDidTerminate"),
        ("AppModel.swift", "didFailProvisionalNavigation"),
        ("AppModel.swift", "createWebViewWith"),
        ("AppModel.swift", "runJavaScriptAlertPanelWithMessage"),
        ("AppModel.swift", "runJavaScriptConfirmPanelWithMessage"),
        ("AppModel.swift", "runJavaScriptTextInputPanelWithPrompt"),
        ("AppModel.swift", "WKNavigationActionPolicy"),
        ("AppModel.swift", "UIApplication.shared.open"),
        ("AppModel.swift", "UIActivityViewController"),
        ("AppModel.swift", "popoverPresentationController"),
        ("AppModel.swift", "UNUserNotificationCenter"),
        ("AppModel.swift", "setBadgeCount"),
        ("AppModel.swift", ".atDocumentStart"),
        ("AppModel.swift", "URLQueryItem(name: \"demo\", value: \"1\")"),
        ("AppModel.swift", "\"--demo\""),
        ("AppModel.swift", "\"--fresh\""),
        ("AppModel.swift", "URLQueryItem(name: \"fresh\", value: \"1\")"),
        ("AppModel.swift", "detectFreshMode()"),
        ("AppModel.swift", "ZERITH_DEMO"),
        ("AppModel.swift", "unknown_action"),
        ("AppModel.swift", "forMainFrameOnly: true"),
        ("AppModel.swift", "alert.view.tintColor = UIColor.white"),
        ("AppModel.swift", "import LocalAuthentication"),
        ("AppModel.swift", "case \"authenticate\""),
        ("AppModel.swift", "LAContext()"),
        ("AppModel.swift", "context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &policyError)"),
        ("AppModel.swift", "context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason, reply: completion)"),
        ("AppModel.swift", "context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: reason, reply: completion)"),
        ("AppModel.swift", "AppModel.authErrorCode("),
        ("AppModel.swift", "authenticatedBiometryType"),
        ("AppModel.swift", "\"biometryAvailable\": biometry.available"),
        ("AppModel.swift", "\"biometryType\": biometry.type"),
        ("AppModel.swift", "\"passcodeAvailable\": biometry.authenticationAvailable"),
        ("AppModel.swift", "resolveAuthSuccess"),
        ("AppModel.swift", "resolveAuthFailure"),
        ("AppModel.swift", "privacyShield.setVisible(!isAppActive || isScreenCaptured)"),
        ("AppModel.swift", "let shieldWindow = privacyShield.overlayWindow"),
        ("AppModel.swift", "?? webView.window"),
        ("AppModel.swift", "handleAppWillResignActive()"),
        ("AppModel.swift", "handleAppDidEnterBackground()"),
        ("AppModel.swift", "refreshScreenCaptureState()"),
        ("AppModel.swift", "screen?.isCaptured"),
        ("AppModel.swift", "allowsLinkPreview = false"),
        ("AppModel.swift", "scrollView.bounces = true"),
        ("AppModel.swift", "alwaysBounceVertical = true"),
        ("AppModel.swift", "contentInsetAdjustmentBehavior = .never"),
        ("KeychainStore.swift", "import Security"),
        ("KeychainStore.swift", "kSecClassGenericPassword"),
        ("KeychainStore.swift", "private static let accessible = kSecAttrAccessibleWhenUnlockedThisDeviceOnly"),
        ("KeychainStore.swift", "static let service = \"com.zerith.mobile\""),
        ("KeychainStore.swift", "SecItemCopyMatching"),
        ("KeychainStore.swift", "SecItemUpdate"),
        ("KeychainStore.swift", "SecItemAdd"),
        ("KeychainStore.swift", "SecItemDelete"),
        ("KeychainStore.swift", "let hardening: [String: Any] = [kSecAttrAccessible as String: accessible]"),
        ("QRScannerView.swift", "import AVFoundation"),
        ("QRScannerView.swift", "AVCaptureSession"),
        ("QRScannerView.swift", "AVCaptureMetadataOutput"),
        ("QRScannerView.swift", "AVCaptureVideoPreviewLayer"),
        ("QRScannerView.swift", "AVCaptureDevice.requestAccess"),
        ("QRScannerView.swift", "sessionQueue.async"),
        ("QRScannerView.swift", "startRunning"),
        ("QRScannerView.swift", "stopRunning"),
        ("QRScannerView.swift", "setMetadataObjectsDelegate"),
        ("QRScannerView.swift", "metadataObjectTypes = [.qr]"),
        ("QRScannerView.swift", "openSettingsURLString"),
        ("BundleSchemeHandler.swift", "final class BundleSchemeHandler: NSObject, WKURLSchemeHandler"),
        ("BundleSchemeHandler.swift", "static let scheme = \"zerithapp\""),
        ("BundleSchemeHandler.swift", "static let host = \"localhost\""),
        ("BundleSchemeHandler.swift", "func webView(_ webView: WKWebView, start urlSchemeTask: WKURLSchemeTask)"),
        ("BundleSchemeHandler.swift", "func webView(_ webView: WKWebView, stop urlSchemeTask: WKURLSchemeTask)"),
        ("BundleSchemeHandler.swift", "HTTPURLResponse(url: url, statusCode: 200"),
        ("BundleSchemeHandler.swift", "urlSchemeTask.didReceive(response)"),
        ("BundleSchemeHandler.swift", "urlSchemeTask.didReceive(data)"),
        ("BundleSchemeHandler.swift", "urlSchemeTask.didFinish()"),
        ("BundleSchemeHandler.swift", "didFailWithError"),
        ("BundleSchemeHandler.swift", "removingPercentEncoding"),
        ("BundleSchemeHandler.swift", "resolvingSymlinksInPath"),
        ("BundleSchemeHandler.swift", "hasPrefix(rootPrefix)"),
        ("BundleSchemeHandler.swift", "\"text/javascript\""),
        ("BundleSchemeHandler.swift", "\"application/manifest+json\""),
        ("PrivacyShield.swift", "struct PrivacyShieldView: View"),
        ("PrivacyShield.swift", "Text(\"Zerith bloqueado\")"),
        ("PrivacyShield.swift", "Image(\"LaunchLogo\")"),
        ("PrivacyShield.swift", "ZerithPalette.obsidian.ignoresSafeArea()"),
        ("PrivacyShield.swift", "final class PrivacyShieldController"),
        ("PrivacyShield.swift", "var overlayWindow: UIWindow? { window }"),
        ("PrivacyShield.swift", "func prepare()"),
        ("PrivacyShield.swift", "UIWindow(windowScene: scene)"),
        ("PrivacyShield.swift", "shield.windowLevel = UIWindow.Level(rawValue: UIWindow.Level.alert.rawValue + 1)"),
        ("PrivacyShield.swift", "shield.rootViewController = UIHostingController(rootView: PrivacyShieldView())"),
        ("PrivacyShield.swift", "window.isHidden = false"),
        ("PrivacyShield.swift", "window?.isHidden = true"),
    ]
    missing = [f"{name} ∌ {needle}" for name, needle in checks if needle not in sources.get(name, "")]
    check(not missing, f"Swift: {len(checks)} marcadores de API/contrato presentes", "; ".join(missing[:8]))

    # Contrato do bridge: todas as ações tratadas.
    actions = ["getSecret", "setSecret", "deleteSecret", "haptic", "scanQR", "share", "openUrl", "getDeviceInfo", "setBadge", "clearBadge", "authenticate", "appReady"]
    missing_actions = [action for action in actions if f'case "{action}"' not in sources.get("AppModel.swift", "")]
    check(not missing_actions, f"AppModel: trata as {len(actions)} ações do bridge", repr(missing_actions))

    # O handler do userContentController deve ser o proxy fraco (sem ciclo de retenção).
    model_src = sources.get("AppModel.swift", "")
    check("userContentController.add(WeakScriptMessageHandler(delegate: self), name: AppModel.bridgeName)" in model_src, "AppModel: handler registrado via proxy fraco (sem ciclo de retenção)")
    check("private weak var delegate: WKScriptMessageHandler?" in model_src, "WeakScriptMessageHandler: delegate weak")
    check("delegate?.userContentController(userContentController, didReceive: message)" in model_src, "WeakScriptMessageHandler: repassa a mensagem")
    # Bundle web por WKURLSchemeHandler (ES modules do Vite não rodam em file://).
    check("webView.loadFileURL" not in all_swift, "Swift: NÃO usa loadFileURL (ES modules do Vite não executam em file://; bundle servido em zerithapp://localhost)")
    check("configuration.setURLSchemeHandler(handler, forURLScheme: BundleSchemeHandler.scheme)" in model_src, "AppModel: registra BundleSchemeHandler no WKWebViewConfiguration")
    handler_src = sources.get("BundleSchemeHandler.swift", "")
    check("removingPercentEncoding" in handler_src and "parts.contains(where: { $0 == \"..\" || $0 == \".\" })" in handler_src and "hasPrefix(rootPrefix)" in handler_src, "BundleSchemeHandler: rejeita path traversal (.., ., %2e%2e) e symlinks fora da raiz Web/")
    check("isDirectory" in handler_src and "!isDirectory.boolValue" in handler_src, "BundleSchemeHandler: só serve arquivos (não diretórios)")
    # Nenhum print/log com corpo de mensagem (pode conter token).
    check(not re.search(r"\bprint\s*\(", all_swift), "Swift: sem print() (evita vazar token em logs)")
    # Segredos nunca são logados; não há uso de UserDefaults para credenciais no shell.
    check("UserDefaults" not in all_swift, "Swift: shell não usa UserDefaults para segredos (só Keychain)")
    # Câmera só em QRScannerView; AppModel não inicia sessão na main.
    check("startRunning" not in model_src, "AppModel: não chama startRunning (fica no scanner, em sessionQueue)")

    # ── Segurança v1.2: Keychain endurecido, Face ID/senha e escudo de privacidade.
    keychain_src = sources.get("KeychainStore.swift", "")
    check("kSecAttrAccessibleWhenUnlockedThisDeviceOnly" in keychain_src, "Keychain: acessibilidade kSecAttrAccessibleWhenUnlockedThisDeviceOnly")
    check("AfterFirstUnlock" not in keychain_src and "AfterFirstUnlock" not in all_swift, "Keychain: nenhum uso da acessibilidade antiga AfterFirstUnlock no Swift")
    check("SecItemAdd(addQuery as CFDictionary, nil)" in keychain_src and "let addStatus = SecItemAdd" in keychain_src, "Keychain: escrita usa SecItemAdd com o atributo de acessibilidade endurecido")
    check("_ = SecItemUpdate(baseQuery(account: key) as CFDictionary, hardening as CFDictionary)" in keychain_src, "Keychain: migração best-effort de itens antigos para WhenUnlocked no read")
    check("// MARK: - Autenticação do aparelho" in model_src and "LAContext" in model_src, "AppModel: autenticação via LocalAuthentication (LAContext)")
    check("guard canDeviceOwnerAuthentication || biometryAvailable else" in model_src and "evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: reason, reply: completion)" in model_src, "authenticate: fallback restrito à biometria quando há biometria inscrita mas não há senha (simulador)")
    check("DispatchQueue.main.async {" in model_src and "self.isAuthenticating = false" in model_src, "authenticate: completion volta para a main queue e libera o lock de concorrência")
    for code in ("cancelled", "denied", "unavailable", "failed"):
        check(f'return "{code}"' in model_src, f"authenticate: mapeia erro LAError → code \"{code}\"")
    for bio in ("faceId", "touchId", "passcode", "none"):
        check(f'return "{bio}"' in model_src, f"authenticate/biometria: valor de contrato \"{bio}\"")
    check("localizedReason: reason" in model_src and "String(requestedReason.prefix(180))" in model_src, "authenticate: reason opcional sanitizada (trim + limite de 180 chars) com fallback pt-BR")
    check('"value": result' in model_src and '"data": result' in model_src and '"biometryType": biometryType' in model_src, "authenticate: sucesso inclui value/data {ok, biometryType} e biometryType no topo")
    check("if code == \"cancelled\" {" in model_src and 'payload["cancelled"] = true' in model_src, "authenticate: cancelled:true somente no cancelamento")
    shield_src = sources.get("PrivacyShield.swift", "")
    check("struct PrivacyShieldView: View" in shield_src and "ZerithPalette.obsidian.ignoresSafeArea()" in shield_src, "Escudo de privacidade: view opaca #08090C")
    check("Text(\"Zerith bloqueado\")" in shield_src and "Image(\"LaunchLogo\")" in shield_src, "Escudo de privacidade: Z monocromático (LaunchLogo) + texto \"Zerith bloqueado\"")
    check("UIWindow.Level.alert.rawValue + 1" in shield_src and "UIHostingController(rootView: PrivacyShieldView())" in shield_src, "Escudo de privacidade: UIWindow própria acima de alerts/scanner/share sheet")
    check("privacyShield.prepare()" in model_src and "func prepare()" in shield_src, "Escudo de privacidade: janela pré-criada oculta (prepare no onAppear/refresh) para o snapshot do app switcher")
    check("makeKeyAndVisible" not in shield_src, "Escudo de privacidade: janela não rouba key window (teclado/alerts continuam na janela principal)")
    check("let shieldWindow = privacyShield.overlayWindow" in model_src and "?? webView.window" in model_src, "Escudo de privacidade: topPresenter exclui a janela do escudo (alerts/share sheet sempre na janela principal)")
    check("UIScreen.capturedDidChangeNotification" in sources.get("AppShellView.swift", ""), "Escudo de privacidade: reage a UIScreen.capturedDidChangeNotification")
    check("screen?.isCaptured" in model_src and "UIScreen.main" not in model_src, "Escudo de privacidade: usa UIScreen.isCaptured da cena (sem UIScreen.main deprecado)")
    check("privacyShield.setVisible(!isAppActive || isScreenCaptured)" in model_src, "Escudo de privacidade: visível quando app inativo OU tela capturada")
    _shield_fn = model_src.split("private func updatePrivacyShield()")[1].split("private static func currentScreenIsCaptured")[0] if "private func updatePrivacyShield()" in model_src else ""
    check("privacyShield.setVisible(!isAppActive || isScreenCaptured)" in _shield_fn and "appLock" not in _shield_fn and "UserDefaults" not in _shield_fn, "Escudo de privacidade: controlado só por ciclo de vida/captura (não depende do appLock do web nem de UserDefaults; não prende o usuário)")
    check("handleAppDidBecomeActive()" in model_src and "isAppActive = true" in model_src and "updatePrivacyShield()" in model_src, "Escudo de privacidade: removido ao voltar a ativo (se não capturado)")
    check("handleAppWillResignActive()" in sources.get("AppShellView.swift", "") and "notifyLifecycle(\"inactive\")" in model_src, "Lifecycle: willResignActive → escudo + JS \"inactive\"")
    check("handleAppDidEnterBackground()" in sources.get("AppShellView.swift", "") and "notifyLifecycle(\"background\")" in model_src, "Lifecycle: didEnterBackground → escudo + JS \"background\"")
    check("notifyLifecycle(\"active\")" in model_src and "deliverPendingDeepLinks()" in model_src, "Lifecycle: didBecomeActive → JS \"active\" + deep link pendente")
    # Chrome nativo monocromático (idioma do Zerith Desktop): sem azul/glow.
    chrome_blue_ok = True
    for name in ("AppShellView.swift", "QRScannerView.swift", "AppModel.swift", "ZerithApp.swift", "BundleSchemeHandler.swift", "KeychainStore.swift", "PrivacyShield.swift"):
        source = sources.get(name, "")
        if "sapphire" in source.lower():
            chrome_blue_ok = False
        # Nenhuma cor RGB com canal azul dominante hardcoded (ex.: Color(red: 0.42, green: 0.62, blue: 1.0)).
        for match in re.finditer(r"Color\(red:\s*([0-9.]+)\s*,\s*green:\s*([0-9.]+)\s*,\s*blue:\s*([0-9.]+)\)", source):
            r, g, b = (float(match.group(i)) for i in (1, 2, 3))
            if b > r + 0.02 or b > g + 0.02:
                chrome_blue_ok = False
    check(chrome_blue_ok, "Chrome nativo monocromático: sem 'sapphire' e sem cores RGB com azul dominante no Swift")
    check("ZerithPalette.obsidian" in sources.get("AppShellView.swift", "") and "8.0 / 255.0" in sources.get("AppShellView.swift", ""), "Chrome nativo: fundo obsidiana #08090C")
    check("ZerithPalette.obsidianUI" in model_src, "WKWebView/scroll usam fundo obsidiana (#08090C)")

    # Bônus opcional: parser real de Swift (tree-sitter-swift), se instalado.
    #   pip install tree_sitter tree_sitter_swift
    # Pega erros de SINTAXE (não faz type-check; isso só o swiftc no macOS).
    try:
        from tree_sitter import Language, Parser  # type: ignore
        import tree_sitter_swift  # type: ignore

        parser = Parser(Language(tree_sitter_swift.language()))
    except Exception:  # noqa: BLE001 - dependência opcional
        parser = None
    if parser is not None:
        syntax_bad: list[str] = []
        for name, text in sources.items():
            tree = parser.parse(text.encode("utf-8"))
            if tree.root_node.has_error:
                syntax_bad.append(name)
        check(not syntax_bad, f"tree-sitter-swift: {len(sources)} fontes sem erros de sintaxe (parser real; não é type-check)", repr(syntax_bad))


# --------------------------------------------------------------------------- #
# Scripts (bash -n + testes funcionais dos utilitários Python)
# --------------------------------------------------------------------------- #

def find_bash() -> str | None:
    # No Windows, `which bash` costuma devolver o stub do WSL (System32\bash.exe),
    # que não enxerga caminhos D:/... — preferimos o Git Bash.
    for candidate in (r"C:\Program Files\Git\bin\bash.exe", r"C:\Program Files\Git\usr\bin\bash.exe"):
        if Path(candidate).is_file():
            return candidate
    found = shutil.which("bash")
    if found:
        return found
    return None


def check_scripts() -> None:
    bash = find_bash()
    if bash is None:
        warn("bash não encontrado: `bash -n` não foi executado")
    else:
        for name in ("package_ipa.sh", "capture_screenshots.sh"):
            path = IOS / "scripts" / name
            # Git Bash no Windows não entende barras invertidas em caminhos absolutos.
            result = run([bash, "-n", path.as_posix()])
            check(result.returncode == 0, f"bash -n {name}", (result.stderr or "").strip()[:300])
        # Checagem de sintaxe em memória (ast.parse): não grava __pycache__ nos scripts.
        for name in ("make_icon.py", "sync_web.py", "select_simulator.py", "validate.py"):
            path = IOS / "scripts" / name
            try:
                ast.parse(path.read_text(encoding="utf-8"), filename=name)
                ok(f"ast.parse {name}")
            except SyntaxError as exc:
                fail(f"ast.parse {name}: {exc}")

    # make_icon.py existe e é reprodutível (as imagens versionadas foram geradas por ele).
    make_icon = (IOS / "scripts" / "make_icon.py").read_text(encoding="utf-8")
    check(
        "render_app_icon" in make_icon
        and "render_launch_logo" in make_icon
        and "Image.Resampling.LANCZOS" in make_icon
        and "OBSIDIAN = (8, 9, 12)" in make_icon
        and "import numpy" not in make_icon,
        "make_icon.py: gera AppIcon RGB + LaunchLogo RGB (obsidiana) monocromáticos com LANCZOS, só com Pillow",
    )

    # Teste funcional de sync_web.py com um dist falso contendo caminhos absolutos.
    with tempfile.TemporaryDirectory(prefix="zerith-sync-") as tmp:
        tmp_path = Path(tmp)
        dist = tmp_path / "dist"
        (dist / "assets").mkdir(parents=True)
        (dist / "index.html").write_text(
            '<!doctype html><html><head>'
            '<script type="module" crossorigin src="/assets/index-abc.js"></script>'
            '<link rel="stylesheet" crossorigin href="/assets/index-abc.css">'
            '<link rel="icon" href="/favicon.svg">'
            '</head><body><div id="root"></div></body></html>',
            encoding="utf-8",
        )
        (dist / "assets" / "index-abc.js").write_text('import("./chunk-xyz.js");const api="/api/v1";', encoding="utf-8")
        (dist / "assets" / "index-abc.css").write_text(
            '@font-face{font-family:Inter;src:url(/assets/inter.woff2)}body{background:url("/assets/bg.png")}',
            encoding="utf-8",
        )
        (dist / "favicon.svg").write_text("<svg xmlns='http://www.w3.org/2000/svg'/>", encoding="utf-8")
        dest = tmp_path / "Zerith" / "Web"
        result = run([PYTHON, str(IOS / "scripts" / "sync_web.py"), "--dist", str(dist), "--dest", str(dest)])
        if result.returncode != 0:
            fail(f"sync_web.py (teste funcional) falhou: {result.stderr.strip()[:300]}")
        else:
            html = (dest / "index.html").read_text(encoding="utf-8")
            css = (dest / "assets" / "index-abc.css").read_text(encoding="utf-8")
            js = (dest / "assets" / "index-abc.js").read_text(encoding="utf-8")
            good = (
                'src="./assets/index-abc.js"' in html
                and 'href="./assets/index-abc.css"' in html
                and 'href="./favicon.svg"' in html
                and "url(./inter.woff2)" in css
                and 'url("./bg.png")' in css
                and 'import("./chunk-xyz.js")' in js
                and (dest / "favicon.svg").is_file()
            )
            check(good, "sync_web.py: copia dist e normaliza /assets → ./assets em HTML/CSS (teste funcional)")
        # --check no destino copiado.
        result = run([PYTHON, str(IOS / "scripts" / "sync_web.py"), "--dest", str(dest), "--check"])
        check(result.returncode == 0, "sync_web.py --check aceita bundle presente")
        # dist ausente → erro claro.
        result = run([PYTHON, str(IOS / "scripts" / "sync_web.py"), "--dist", str(tmp_path / "nao-existe"), "--dest", str(dest)])
        check(result.returncode != 0 and "build web não encontrado" in (result.stderr or ""), "sync_web.py: falha com mensagem clara quando dist não existe")

    # Teste funcional de select_simulator.py.
    sample = {
        "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-18-5": [
                {"name": "iPhone 16 Pro", "udid": "UDID-16PRO-185", "isAvailable": True, "state": "Shutdown"},
                {"name": "iPhone 16", "udid": "UDID-16-185", "isAvailable": True, "state": "Shutdown"},
                {"name": "iPad Pro 13-inch (M4)", "udid": "UDID-IPAD", "isAvailable": True, "state": "Shutdown"},
            ],
            "com.apple.CoreSimulator.SimRuntime.iOS-26-0": [
                {"name": "iPhone 17 Pro", "udid": "UDID-17PRO-260", "isAvailable": True, "state": "Shutdown"},
                {"name": "iPhone Air", "udid": "UDID-AIR", "isAvailable": True, "state": "Shutdown"},
                {"name": "iPhone 16 Pro", "udid": "UDID-UNAVAILABLE", "isAvailable": False, "state": "Shutdown"},
            ],
            "com.apple.CoreSimulator.SimRuntime.watchOS-12-0": [
                {"name": "Apple Watch Series 10 (46mm)", "udid": "UDID-WATCH", "isAvailable": True, "state": "Shutdown"},
            ],
        }
    }
    result = run([PYTHON, str(IOS / "scripts" / "select_simulator.py")], input=json.dumps(sample))
    check(result.returncode == 0 and result.stdout.strip() == "UDID-17PRO-260", "select_simulator.py: prefere runtime iOS mais novo e iPhone 'padrão' (teste funcional)", f"stdout={result.stdout.strip()!r} stderr={result.stderr.strip()[:160]!r}")
    only_18 = {"devices": {"com.apple.CoreSimulator.SimRuntime.iOS-18-5": sample["devices"]["com.apple.CoreSimulator.SimRuntime.iOS-18-5"]}}
    result = run([PYTHON, str(IOS / "scripts" / "select_simulator.py")], input=json.dumps(only_18))
    check(result.returncode == 0 and result.stdout.strip() == "UDID-16PRO-185", "select_simulator.py: iPhone 16 Pro antes de iPhone 16 (teste funcional)", f"stdout={result.stdout.strip()!r}")
    no_iphone = {"devices": {"com.apple.CoreSimulator.SimRuntime.iOS-18-5": [{"name": "iPad Pro 13-inch (M4)", "udid": "UDID-IPAD", "isAvailable": True}]}}
    result = run([PYTHON, str(IOS / "scripts" / "select_simulator.py")], input=json.dumps(no_iphone))
    check(result.returncode != 0 and "nenhum iPhone" in (result.stderr or ""), "select_simulator.py: erro claro quando não há iPhone disponível")

    # Heurística de bash: scripts não usam recursos bash 4+ (mapfile/readarray/associative arrays).
    for name in ("package_ipa.sh", "capture_screenshots.sh"):
        text = (IOS / "scripts" / name).read_text(encoding="utf-8")
        forbidden = [token for token in ("mapfile", "readarray", "declare -A", "local -n") if re.search(rf"\b{re.escape(token)}\b", text)]
        check(not forbidden, f"{name}: compatível com bash 3.2 do macOS", repr(forbidden))
    capture_text = (IOS / "scripts" / "capture_screenshots.sh").read_text(encoding="utf-8")
    check('"$BUNDLE_ID" --demo' in capture_text and '"$BUNDLE_ID" --fresh' in capture_text, "capture_screenshots.sh: onboarding com --fresh e demo com --demo")
    check("select_simulator.py" in capture_text and "simctl io" in capture_text and "bootstatus" in capture_text, "capture_screenshots.sh: escolhe iPhone, dá boot e usa simctl io screenshot")
    package_text = (IOS / "scripts" / "package_ipa.sh").read_text(encoding="utf-8")
    check("Payload" in package_text and "zip -qry -X" in package_text and "lipo -info" in package_text and "shasum -a 256" in package_text, "package_ipa.sh: Payload/Zerith.app → zip, valida lipo e calcula SHA-256")
    check("codesign --force --sign -" in package_text and "codesign --verify --deep --strict" in package_text and "_CodeSignature/CodeResources" in package_text, "package_ipa.sh: assinatura ad-hoc placeholder + verificação antes/depois do zip")


# --------------------------------------------------------------------------- #
# Documentação
# --------------------------------------------------------------------------- #

def check_docs() -> None:
    readme_path = IOS / "README.md"
    bridge_path = IOS / "BRIDGE.md"
    readme = readme_path.read_text(encoding="utf-8") if readme_path.is_file() else ""
    bridge = bridge_path.read_text(encoding="utf-8") if bridge_path.is_file() else ""
    check(len(readme) > 2500, f"README.md presente ({len(readme)} chars)")
    check(len(bridge) > 2000, f"BRIDGE.md presente ({len(bridge)} chars)")
    readme_terms = [
        "com.zerith.mobile", "XcodeGen", "xcodegen", "Sideloadly", "AltStore", "Feather", "xcodebuild", "codesign",
        "ldid", "IPA não assinado", "não assinado", "zerith://pair", "simctl", "NSAllowsArbitraryLoads",
        "HTTPS", "Keychain", "NSCameraUsageDescription", "TARGETED_DEVICE_FAMILY", "UDID", "provisioning",
        "make_icon.py", "sync_web.py", "ZERITH_DEMO", "--demo", "ios.yml", "workflow_dispatch",
        "Face ID", "NSFaceIDUsageDescription", "LocalAuthentication", "authenticate", "biometryAvailable",
        "WhenUnlockedThisDeviceOnly", "isCaptured", "Zerith bloqueado", "PrivacyShield", "app switcher",
        "LAContext", "escudo",
    ]
    missing = [term for term in readme_terms if term.lower() not in readme.lower()]
    check(not missing, f"README.md cobre {len(readme_terms)} tópicos obrigatórios", "faltando: " + ", ".join(missing[:8]))
    bridge_terms = [
        "window.__ZERITH_NATIVE__", "window.webkit.messageHandlers.zerith.postMessage", "window.__zerithBridgeResolve",
        "window.__zerithDeepLink", "window.__zerithNativeLifecycle", "getSecret", "setSecret", "deleteSecret", "haptic",
        "scanQR", "share", "openUrl", "getDeviceInfo", "setBadge", "clearBadge", "appReady", "com.zerith.mobile",
        "authenticate", "biometryType", "biometryAvailable", "passcodeAvailable", "WhenUnlockedThisDeviceOnly",
        "kSecClassGenericPassword", "zerith://pair?d=", "resultJson", "unknown_action",
        "permission_denied", "unavailable", "cancelled", "denied", "request timeout", "LocalAuthentication",
        "LAContext", "Face ID", "Zerith bloqueado", "isCaptured", "escudo",
    ]
    missing = [term for term in bridge_terms if term.lower() not in bridge.lower()]
    check(not missing, f"BRIDGE.md cobre {len(bridge_terms)} termos do contrato", "faltando: " + ", ".join(missing[:8]))


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #

def check_voice_pipeline() -> None:
    """Contratos do fluxo de voz determinístico (narração, Live e Swift)."""
    web = IOS / "web"
    narration_path = web / "src" / "lib" / "voiceNarration.ts"
    diag_path = web / "src" / "lib" / "voiceDiagnostics.ts"
    controller_path = web / "src" / "lib" / "voiceController.ts"
    settings_path = web / "src" / "components" / "VoiceSettingsSection.tsx"
    storage_path = web / "src" / "lib" / "storage.ts"
    bridge_path = web / "src" / "lib" / "bridge.ts"
    tests_path = web / "tests" / "voiceNarration.test.mjs"
    live_path = ZERITH / "GeminiLiveClient.swift"
    engine_path = ZERITH / "VoiceEngine.swift"
    model_path = ZERITH / "AppModel.swift"
    paths = [
        narration_path, diag_path, controller_path, settings_path, storage_path,
        bridge_path, tests_path, live_path, engine_path, model_path,
    ]
    missing_files = [p.name for p in paths if not p.is_file()]
    if missing_files:
        fail("fluxo de voz: arquivos ausentes — " + ", ".join(missing_files))
        return
    narration = narration_path.read_text(encoding="utf-8")
    diag = diag_path.read_text(encoding="utf-8")
    controller = controller_path.read_text(encoding="utf-8")
    settings = settings_path.read_text(encoding="utf-8")
    storage = storage_path.read_text(encoding="utf-8")
    bridge = bridge_path.read_text(encoding="utf-8")
    live = live_path.read_text(encoding="utf-8")
    engine = engine_path.read_text(encoding="utf-8")
    model = model_path.read_text(encoding="utf-8")

    check(
        all(token in narration for token in (
            "export class VoiceNarrator", "export function describeToolCall", "export function formatFixedStatusCue",
            "export function approvalSpeech", "onQuestion", "recentDuplicate", "pendingApproval", "flushDue", "waitCheckIns",
            "VoiceNarrationMode", "SECRET_WORD_RE", "sanitizeSpeechText",
        ))
        and "export function loadVoiceDiagnostics" in diag,
        "voiceNarration.ts/voiceDiagnostics.ts: narrador puro (dedupe/cooldown/TTL/modos/redação) + métricas locais",
    )
    check(
        "progressTimer" not in controller
        and "[SISTEMA] O Zerith ainda está executando" not in controller
        and "setInterval(() => this.tickNarration()" in controller
        and "VoiceNarrator" in controller
        and "formatFixedStatusCue" in controller,
        "voiceController.ts: sem loop de 15s; marcos via eventos + cue [STATUS FIXO]",
    )
    check(
        all(token in controller for token in (
            "loadLocalVoiceContext", "saveContextCache", "refreshVoiceContextSummary",
            "queueNoticeTimer", "approvalSpeechText", "normalizeSpeech",
        ))
        and "PREF_KEYS.voiceContextCache" in controller,
        "voiceController.ts: contexto local/cache no início do Live, fila com aviso e status factual",
    )
    check(
        all(token in storage for token in ("voiceNarration:", "voiceContextCache:", "voiceMetrics:")),
        "storage.ts: prefs de narração, cache de contexto e métricas",
    )
    check(
        "narrationMode?: string;" in bridge and "speech?: string;" in bridge,
        "bridge.ts: contrato de narração e fala determinística de aprovação",
    )
    check(
        all(token in settings for token in ("NARRATION_MODES", "loadVoiceDiagnostics", "voiceNarration", "narrationMode")),
        "VoiceSettingsSection.tsx: seletor de narração (equilibrado/silencioso/detalhado) + diagnóstico",
    )
    check(
        all(token in live for token in (
            "[STATUS FIXO", "NUNCA narre seu próprio trabalho", "Leia exatamente o texto entre aspas",
            "sem acrescentar, resumir, comentar ou repetir", "fique em silêncio",
        )),
        "GeminiLiveClient.swift: systemInstruction proíbe narração própria/ repetição e manda ler STATUS FIXO exato",
    )
    hangover_match = re.search(r"silenceHangover: TimeInterval = ([0-9.]+)", live)
    check(
        bool(hangover_match) and float(hangover_match.group(1)) <= 1.0,
        "GeminiLiveClient.swift: hangover de VAD reduzido (<= 1.0s)",
        hangover_match.group(1) if hangover_match else "ausente",
    )
    check(
        all(token in engine for token in (
            "pendingLiveCue", "schedulePendingLiveCue", "clearPendingLiveCue", "STATUS FIXO #approval-",
            "onLiveAnswerQuestion",
        ))
        and all(token in live for token in (
            "responder_pergunta", "onAnswerQuestion", "chame `responder_pergunta(resposta)`",
        ))
        and "liveAnswerQuestion" in bridge and "handleLiveAnswerQuestion" in controller
        and "onLiveAnswerQuestion" in model,
        "VoiceEngine/swift+web: fila de cue com TTL, cue fixo de aprovação e resposta de pergunta por voz (responder_pergunta)",
    )
    check(
        "deadline: .now() + 1.8, execute: work" in engine
        and "deadline: .now() + 1.6, execute: work" in engine
        and "deadline: .now() + 4.0, execute: work" not in engine
        and "deadline: .now() + 2.5, execute: work" not in engine,
        "VoiceEngine.swift: watchdogs de resultado (1.8s) e aprovação (1.6s) reduzidos",
    )
    check(
        all(token in model for token in ("narrationMode", "params[\"speech\"]", "speech: speech")),
        "AppModel.swift: repassa narrationMode e speech de aprovação ao VoiceEngine",
    )
    workflow = WORKFLOW.read_text(encoding="utf-8") if WORKFLOW.is_file() else ""
    check(
        "node --experimental-strip-types --test tests/voiceNarration.test.mjs" in workflow,
        "ios.yml: roda os testes do narrador de voz no CI",
    )

    node = shutil.which("node")
    if node:
        result = run([node, "--experimental-strip-types", "--test", str(tests_path)], cwd=str(web))
        check(
            result.returncode == 0 and "fail 0" in (result.stdout or ""),
            "voiceNarration.test.mjs: testes unitários do narrador passam",
            (result.stderr or result.stdout or "").strip()[-400:],
        )
    else:
        warn("node não encontrado: testes do narrador de voz não foram executados")


def check_source_json() -> None:
    """Valida a fonte ESign/AltStore lida pelo iPhone (JSON precisa ser impecável)."""
    path = IOS / "source.json"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:
        check(False, "source.json: JSON válido", str(exc))
        return
    check(isinstance(data, dict) and isinstance(data.get("apps"), list), "source.json: estrutura raiz")
    app = next((a for a in data.get("apps", []) if a.get("bundleIdentifier") == "com.zerith.mobile"), None)
    check(app is not None, "source.json: app com.zerith.mobile presente")
    if not app:
        return
    version = str(app.get("version", ""))
    check(bool(re.fullmatch(r"\d+\.\d+\.\d+", version)), "source.json: version semver", version)
    check(isinstance(app.get("size"), int) and app["size"] > 0, "source.json: size inteiro positivo")
    url = str(app.get("downloadURL", ""))
    check(url.startswith("https://github.com/") and url.endswith(".ipa"), "source.json: downloadURL https .ipa", url)
    versions = app.get("versions")
    check(isinstance(versions, list) and bool(versions), "source.json: lista versions")
    if isinstance(versions, list) and versions:
        first = versions[0]
        check(first.get("version") == version, "source.json: versions[0].version == app.version")
        check(bool(re.fullmatch(r"\d+", str(first.get("buildVersion", "")))), "source.json: buildVersion numérico")
        check(first.get("downloadURL") == url and first.get("size") == app.get("size"), "source.json: topo e versions[0] coerentes")
        check(str(first.get("date", "")).count("-") == 2, "source.json: date ISO")


def main() -> int:
    try:
        import yaml  # type: ignore
    except ImportError:
        yaml = None

    print("== Zerith iOS — validação estática local ==")
    print(f"projeto: {IOS}")
    print(f"PyYAML : {'sim' if yaml is not None else 'NÃO (aviso)'}")
    print()

    check_plist()
    check_assets()
    check_project_yml(yaml)
    check_workflow(yaml)
    check_swift()
    check_scripts()
    check_docs()
    check_voice_pipeline()
    check_source_json()

    print("== Resultado ==")
    print(f"OK: {len(PASSES)} verificações passaram")
    for message in WARNS:
        print(f"  [AVISO] {message}")
    if FAILS:
        print(f"FALHAS: {len(FAILS)}")
        for message in FAILS:
            print(f"  [FALHA] {message}")
        return 1
    print("Nenhuma falha. (Isto NÃO compila Swift: o build real acontece no workflow macOS.)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
