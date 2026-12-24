#!/usr/bin/env python3
"""The Omasky overlay's pure logic and Feed, checked offscreen with no daemon.

tests/qml/shell.qml drives Model.js, Geometry.js, Theme.js and Feed.qml; the
fakes (tests/fake-omasky.sh and tests/fake-hyprctl.sh) play events.jsonl, stop
the daemon on demand and record each hyprctl argv. Needs quickshell; a missing
one fails.
"""
import os, re, shutil, subprocess, sys, tempfile, threading
from pathlib import Path

OVERLAY = Path(__file__).resolve().parents[1]
TESTS = OVERLAY / "tests"

if shutil.which("quickshell") is None:
    raise SystemExit("quickshell is not installed; the overlay's logic cannot be checked")
for script in ("fake-omasky.sh", "fake-hyprctl.sh"):
    assert os.access(TESTS / script, os.X_OK), f"tests/{script} is not executable"
if not (OVERLAY / "BarModel.js").exists():
    raise SystemExit("BarModel.js is missing: T10, T11, T14, T18 and T19 cannot run")

env = dict(os.environ, QT_QPA_PLATFORM="offscreen")
for name in ("WAYLAND_DISPLAY", "DISPLAY", "QT_QPA_PLATFORMTHEME"):
    env.pop(name, None)

ANSI = re.compile(r"\x1b\[[0-9;]*m")
EXPECTED_TESTS = [
    "estados_do_daemon_viram_sete_da_gota",
    "so_anima_em_escuta_pensando_trabalhando",
    "concluido_so_apos_trabalho_sem_erro",
    "legendas_truncadas_e_sem_controle",
    "legendas_expiram_no_prazo",
    "reuniao_e_notas_ocultam_tudo",
    "passo_sensivel_esconde_o_texto_da_resposta",
    "passo_sensivel_e_pegajoso_no_turno",
    "erro_sacode_uma_vez_com_texto_fixo",
    "erro_continua_visivel_depois_do_idle",
    "superficie_so_existe_com_atividade",
    "tema_le_colors_toml_e_cai_no_padrao",
    "geometria_da_janela_ativa_e_do_workspace",
    "geometria_guarda_so_numeros",
    "caixa_da_legenda_cabe_na_tela",
    "feed_le_o_fixture_e_desiste_com_daemon_parado",
    "feed_consulta_hyprctl_so_com_argv_fixo",
    "todo_text_do_overlay_usa_plaintext",
    "superficie_e_click_through_overlay_sem_foco",
    "sem_shell_nem_servico_remoto_nem_escrita",
    "animacao_infinita_so_condicionada_e_sem_timer_repetido",
    "arquivos_adaptados_tem_cabecalho_e_third_party_tem_a_licenca",
    "orb_e_caption_carregam_em_cada_estado_sem_erro",
    "foco_de_workspace_emite_passo_antes_da_resposta",
    "intent_do_usuario_emite_passo_generico",
    "bar_guarda_legendas_e_limpa_ao_fechar",
    "bar_confirmar_e_cancelar_usam_o_id_exibido",
    "bar_foco_so_em_idle_ou_interrupted",
    "bar_quebra_linha_e_bidi_visiveis",
    "bar_texto_invisivel_e_controle_visiveis",
    "bar_permitir_so_apos_pending_com_mesmo_id",
    "bar_textos_pt_e_en_tem_as_mesmas_chaves",
    "bar_ocultacao_temporaria_preserva_conteudo",
    "bar_fechada_ignora_legendas",
    "bar_traduz_pedido_e_mantem_conteudo_cru",
]
EXPECTED_HYPR = ["-j monitors", "-j monitors", "-j clients", "-j activewindow", "-j monitors"]
fixture_lines = [l for l in (TESTS / "events.jsonl").read_text().splitlines() if l.strip()]

with tempfile.TemporaryDirectory(prefix="omasky-overlay-") as directory:
    root = Path(directory)
    harness = root / "config"
    fake = root / "fake"
    harness.mkdir()
    fake.mkdir()
    shutil.copy(TESTS / "qml/shell.qml", harness / "shell.qml")
    for name in ("Feed.qml", "Model.js", "Geometry.js", "Theme.js",
                 "Orb.qml", "Caption.qml", "Captions.qml", "BarModel.js"):
        shutil.copy(OVERLAY / name, harness / name)
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    env.update(XDG_RUNTIME_DIR=str(runtime), FAKE_DIR=str(fake),
               FAKE_FIXTURE=str(TESTS / "events.jsonl"),
               FAKE_OMASKY=str(TESTS / "fake-omasky.sh"),
               FAKE_HYPRCTL=str(TESTS / "fake-hyprctl.sh"),
               EXPECTED_EVENTS=str(len(fixture_lines)))

    shell = subprocess.Popen(["quickshell", "-p", str(harness)], stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, text=True, env=env)
    timer = threading.Timer(60, shell.kill)
    timer.start()
    lines = []
    for line in shell.stdout:
        lines.append(line)
        if re.search(r"qml:\s+(ALL OK|\d+ FAILED)", ANSI.sub("", line)):
            break
    timer.cancel()
    shell.kill()
    shell.wait()
    plain = ANSI.sub("", "".join(lines))
    hypr_log = fake / "hypr.log"
    hypr = hypr_log.read_text().split("\n")[:-1] if hypr_log.exists() else []

checks = re.findall(r"qml:\s+(ok|FAIL)\s+(.*?)\s*$", plain, re.MULTILINE)
failed = [name for state, name in checks if state == "FAIL"]
for state, name in checks:
    print(f"{state:4} {name}")

# CA22: fixed hyprctl argv, only on target steps or leaving idle.
name = "feed_consulta_hyprctl_so_com_argv_fixo"
if hypr == EXPECTED_HYPR:
    print(f"ok   {name}")
    checks.append(("ok", name))
else:
    print(f"FAIL {name}: got {hypr}, wanted {EXPECTED_HYPR}")
    failed.append(f"hypr argv was {hypr}")
    checks.append(("FAIL", name))

def static_check(name, errors):
    if errors:
        print(f"FAIL {name}: " + "; ".join(errors))
        failed.append(name + ": " + "; ".join(errors))
        checks.append(("FAIL", name))
    else:
        print(f"ok   {name}")
        checks.append(("ok", name))


def qml_files():
    return sorted(OVERLAY.rglob("*.qml"))


def text_blocks(source):
    for m in re.finditer(r"\bText\s*\{", source):
        i = m.end() - 1
        depth = 0
        quote = None
        while i < len(source):
            ch = source[i]
            if quote is not None:
                if ch == "\\":
                    i += 2
                    continue
                if ch == quote:
                    quote = None
            elif ch in ('"', "'"):
                quote = ch
            elif ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    yield source[m.start():i + 1]
                    break
            i += 1


# CA23: every Text block in the overlay QML uses plain text.
errs = []
for path in qml_files():
    source = path.read_text()
    for block in text_blocks(source):
        if not re.search(r"textFormat\s*:\s*Text\.PlainText\b", block):
            errs.append(f"{path.relative_to(OVERLAY)} has a Text without Text.PlainText")
static_check("todo_text_do_overlay_usa_plaintext", errs)

# CA24: one click-through overlay surface, without focus or input handlers.
errs = []
surface_text = (OVERLAY / "Surface.qml").read_text() if (OVERLAY / "Surface.qml").exists() else ""
if not surface_text:
    errs.append("Surface.qml is missing")
for token in ("mask: Region {}", "WlrLayer.Overlay", "WlrKeyboardFocus.None",
              '"omasky-overlay"', "ExclusionMode.Ignore"):
    if token not in surface_text:
        errs.append(f"Surface.qml missing {token}")
for token in ("MouseArea", "HoverHandler", "TapHandler"):
    if token in surface_text:
        errs.append(f"Surface.qml has {token}")
static_check("superficie_e_click_through_overlay_sem_foco", errs)

# CA25: no shell, remote service, file writes or forbidden word in QML/JS.
errs = []
forbidden = ("sh -c", "SKYDIVE_", "Socket", "WebRTC", "setText(", "writeAdapter")
for path in sorted(list(OVERLAY.rglob("*.qml")) + list(OVERLAY.rglob("*.js"))):
    source = path.read_text()
    for token in forbidden:
        if token in source:
            errs.append(f"{path.relative_to(OVERLAY)} contains {token!r}")
static_check("sem_shell_nem_servico_remoto_nem_escrita", errs)

# CA26: infinite animations only run while animated; no repeating timer.
errs = []
for path in qml_files():
    source = path.read_text()
    if re.search(r"\brepeat\s*:\s*true\b", source):
        errs.append(f"{path.relative_to(OVERLAY)} has a repeating timer")
    for m in re.finditer(r"Animation\.Infinite", source):
        window = source[max(0, m.start() - 240):m.end() + 240]
        if not re.search(r"running\s*:[^\n]*\banimated\b", window):
            errs.append(f"{path.relative_to(OVERLAY)} has Animation.Infinite not tied to animated")
static_check("animacao_infinita_so_condicionada_e_sem_timer_repetido", errs)

# CA27: adapted files carry the header and THIRD_PARTY.md carries the license.
errs = []
for name in ("Surface.qml", "Geometry.js"):
    path = OVERLAY / name
    text = path.read_text() if path.exists() else ""
    head = text[:400]
    for token in ("Adapted from skydive-omarchy", "Ivan Malison", "THIRD_PARTY.md"):
        if token not in head:
            errs.append(f"{name} header missing {token}")
third_party = None
for base in (OVERLAY, OVERLAY.parent, OVERLAY.parent.parent):
    candidate = base / "THIRD_PARTY.md"
    if candidate.exists():
        third_party = candidate
        break
if third_party is None:
    errs.append("THIRD_PARTY.md is missing")
else:
    license_text = third_party.read_text()
    for token in ("Ivan Malison", "Permission is hereby granted"):
        if token not in license_text:
            errs.append(f"THIRD_PARTY.md missing {token}")
static_check("arquivos_adaptados_tem_cabecalho_e_third_party_tem_a_licenca", errs)

# The expected check names, exactly once each.
seen = [n for _, n in checks]
missing = [n for n in EXPECTED_TESTS if n not in seen]
if missing:
    failed.append("missing checks: " + ", ".join(missing))

# No QML error or warning while the daemon is stopped.
problems = [l for l in plain.splitlines() if re.match(r"\s*(ERROR|WARN)\b", l)]
if problems:
    print("FAIL no QML error or warning in the output")
    for line in problems[:5]:
        print("     " + line)
    failed += problems
else:
    print("ok   no QML error or warning in the output")
    checks.append(("ok", "no QML error or warning in the output"))

assert checks, "the harness produced no checks:\n" + plain[-2000:]
assert not failed, "failed: " + "; ".join(failed)
assert "ALL OK" in plain, "harness did not finish:\n" + plain[-2000:]
print(f'{{"qml_logic_checks": {len(checks)}, "failed": 0}}')
