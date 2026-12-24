# Roadmap

- [x] Fase 0: auditoria do Omarchy e estudo de Opensky, omarchy-brain-voice e omarchy-voice.
- [x] Fase 1: daemon Rust, Superwhisper, edge-tts, IPC, máquina de estados, intents locais (testes passando; ver limitações).
- [x] Fase 2: providers API-first (API key, base URL, modelos, teste de conexão) e Omarchy Discovery (testados com servidor simulado; ver limitações).
- [x] Fase 3 (3a e 3b): orquestrador, agentes especializados, Tool Registry e Policy Gate. Entregue: providers com tool calling (openai-chat e anthropic), `agents.toml`, Tool Registry com autorização e validação de schema, ferramentas de leitura, laço do agente, delegação (profundidade 1), integração no daemon e CLI `omasky agents list|ask`. Testado só com servidor simulado; ver pendências.
- [ ] Fase 4: controle do desktop (Hyprland), Vision, leitura de tela, plugin Quickshell, Claude CLI opcional.
  - Fase 4a (desktop por voz e ferramentas de ação, confirmação): implementada e ligada no daemon (`omasky confirm`/`deny`, agente `desktop` opt-in). Pendente: smoke manual no Hyprland real antes de ativar o agente `desktop`; TOCTOU da janela ativa e endereço (4b); multi-monitor; tema; Quickshell (4c, entregue); Claude CLI (4d, entregue).
  - Fora de escopo da 4a: troca de tema (`omarchy commands --json` mostra só `omarchy theme set <theme-name>`, que exige argumento, e `omarchy theme bg next`, que troca o fundo, não o tema; não existe comando de argv fixo para trocar/próximo tema); Vision e leitura de tela (4b); plugin Quickshell (4c, entregue depois); Claude CLI opcional (4d, entregue depois); `o.workspaces.*`; janela por endereço.
- [x] Fase 4b: leitura de tela (Vision) por OCR local (`grim` + `tesseract` em memória, ferramenta `read_screen` com permissão de uso único, intents "leia a tela"). Entregue. Pendências: smoke real; pacote `por` do tesseract (precisa de aprovação); vários monitores; imagem a modelo de visão remoto (fora de escopo); resumo falado pelo Edge TTS (externo) mesmo com provider local; `grim -g` captura pixels (janela pode mudar entre geometria e captura).
- [x] Fase 4c: plugin Quickshell `omasky.status` (ícone por estado, card, atalho via `omasky shortcut`, `omasky plugin install`). Entregue, ainda sem instalar. Pendências: ver o card no Quickshell real após instalar; embutir o plugin no pacote na 5c.
- [x] Fase 4d: provider opcional `claude-cli` (`claude -p` no plano do usuário, só texto, remoto, opt-in; `providers test` sem consultar o modelo). Entregue. Pendências: smoke real (`omasky providers test claude`, depois `omasky agents ask orchestrator "diga oi"`; gasta plano); `-p` com stdin e o formato do `auth status` deslogado (a forma logada já é conhecida: JSON com `loggedIn`, `authMethod: "claude.ai"`, `apiProvider`, `subscriptionType`); tool calling pelo Claude CLI (fora de escopo).
- [x] Fase 4e: intents do usuário (`~/.config/omasky/intents.toml`, modelo em `config/intents.example.toml`), `omasky intents list|test`. Pendências: smoke real do `gtk-launch`; hook de reunião na 5b; rotas candidatas da allowlist ainda NÃO incluídas (launch about/manual/spotify/signal/1password, menu clipboard/emoji, toggle notification silencing, theme switcher etc.).
- [x] Fase 5a: Task Worker (`tasks.toml`, `bwrap`, `omasky tasks`, agente `tasks` opt-in, confirmação por voz, logs). Entregue com pendências: smoke real (`omasky tasks check`, `tasks run listar_downloads --yes`); seccomp; `--bind-fd` (TOCTOU dos binds); resumo falado da saída.
- [x] Fase 5b: modos reunião (`meeting`), notas (`notes`) e `normal`, desligados por padrão (`[modes]`, `[modes.notes]`), frases de controle pt-BR/en-US, notas 0600 em pasta 0700, protocolo `SetMode`/`GetMode`/`Event::Mode` e CLI `omasky mode`. Entregue. Pendências: o plugin Quickshell mostrar o modo; smoke real (voz, `omasky mode`, nota ditada); limpeza das notas pelo usuário (o Omasky nunca apaga).
- [x] Fase 4f: análise global de workspace (read_workspace, reveal opt-in, window_titles). Entregue. Pendências: provider remoto real de visão (OpenAI/Anthropic) ainda não testado (o reveal com provider local real só rodou com `hy4-flash-free` em config temporária; ver 4h); tesseract `por`; títulos em `get_windows`.
- [x] Fase 4g: overlay na tela (gota, legendas, passos). Pendências: smoke real no Hyprland (camada mapeada e oculta conferida com `hyprctl layers`; faltam click-through e voo), voo entre monitores, prévia do plugin.
- [x] Fase 4h: rota de imagem na análise de workspace (`[agents.vision] vision_route`, provider `images = true`, captura JPEG pelo `grim`, serialização OpenAI/Anthropic, pergunta própria e uso único, avisos e exemplos). Pendências: provider remoto real de visão (OpenAI/Anthropic) não testado; `images = true` declarativo não é verificado pelo teste de conexão; a chave do Secret Service do provider `local` configurado responde 401 e o modelo padrão `deepseek-v4.1-flash-free` responde 429 (config do usuário intacta).
- [x] Fase 5c: unidade systemd de usuário e PKGBUILD (rascunhos, não instalados nem testados com `makepkg`).
- [x] Fase 6: endurecimento seguro. Entregue: segurar para falar (`omasky shortcut set --hold` + `omasky release`), Esc duas vezes opt-in com `non_consuming`, `omasky doctor [--online]` somente leitura e avisos de privacidade compartilhados entre `start` e `doctor`. Pendências na seção da Fase 6.
- [x] Fase 7: níveis de autonomia (`confirm`, `dry-run` e `guide` por config `[autonomy] mode` ou voz, estado só em memória, plano sem execução nem confirmação no overlay e na fala, `TaskRun` recusado, `GetAutonomy`/`Event::Autonomy` e `omasky doctor`). Entregue. Pendências: smoke real no Hyprland com overlay; voz real no Superwhisper; plugin Quickshell exibindo o rótulo prefixado; modo background, safety gate novo e MCP ficam para a Fase 8.
- [x] Pesquisa na web por voz: atalho local pt-BR/en-US (`pesquisar`/`buscar`/`search`, substantivos só com sufixo de web, escopos notícias/imagens/vídeos), tabela fixa de escopos, percent-encoding, limite de 100 caracteres, ferramenta `web_search` Write opt-in do agente `desktop` e plano com rótulo fixo em `dry-run`/`guide`. Entregue. Pendências: verificar `omarchy launch browser <url>` em máquina real, foco do navegador no workspace, transcrição real com acentos e rótulo no overlay; risco aceito de texto da tela induzir `web_search` via `read_screen`.
- [x] Janela por nome (Fase 8): "analisa o navegador/terminal/editor" por alias fixo, sem depender do foco (`ReadWindow`, `find_window`, `read_window`, decisão 52). Entregue. Pendências: smoke real no Hyprland (classes, OCR de janela sem foco, voz); em outro workspace a leitura é a do workspace inteiro.
- [x] Listar pasta por voz (Fase 8): `list_directory` somente leitura com allowlist `[folders]`, grant de uso único, sem conteúdo de arquivo (decisão 53). Entregue. Pendências: smoke real; filtro de nomes só pega nome exato; ordenação só por nome.

## Limitações da Fase 1

- Ir para workspace, fechar janela, maximizar e trocar tema ficam para as fases 3 e 4 (dependem de `hyprctl` em Lua e do Tool Registry).
- Sem modo reunião/notas: ainda não há o que desligar durante sessões.
- Sem atalhos do Hyprland, serviço systemd nem overlay.
- A fala por edge-tts e a escuta pelo microfone foram exercitadas pelo daemon de ponta a ponta: listening, transcribing, thinking, speaking, idle.

## Limitações da Fase 2

- Os provedores foram testados só contra um servidor HTTP simulado local. Nenhuma chamada real a OpenAI, Anthropic ou OpenRouter foi feita (não há chave configurada). Rode `omasky providers test <id>` com a sua chave para validar.
- Sem streaming; as capacidades no `providers.toml` são declarativas. Tool calling entrou na Fase 3.
- Gemini e a OpenAI Responses API ficam fora até serem necessários.
- Atalhos do Hyprland são lidos de texto (`omarchy menu keybindings --print`); o formato pode mudar entre versões.

## Pendências da Fase 3

- Validação com provider real: ninguém testou OpenAI, Anthropic ou OpenRouter de verdade; só servidor simulado.
- `cargo audit` não rodado.
- Discovery faz I/O síncrona dentro do código async (usar `spawn_blocking`) e lê sem limite de tamanho.
- Eventos de ferramenta se perdem quando o turno termina em erro.
- O `task` da delegação não tem marcação de origem.
- `no_proxy` do cliente HTTP dos provedores não tem teste automatizado.
- Chaves não passam por zeroize.

## Pendências da Fase 6

- Hyprland real não foi exercitado: o modo segurar (`listen`/`release`), o Esc `non_consuming` e os conflitos vistos por `hyprctl binds -j` só têm teste de texto/ambiente simulado. Smoke: segure `SUPER + ALT + V`, solte e dê Esc duas vezes.
- A sintaxe Lua do bloco Esc tem teste de texto, não de execução; se o `bindings.lua` não carregar, rode `omasky shortcut esc off --yes` e confira com `hyprctl reload`.
- `omasky release` com um `listen` atrasado mais de 1,2 s deixa a gravação ligada até Esc duas vezes, `cancel` ou toggle.
- O `omasky doctor` só vê o PATH e o ambiente do usuário: `hyprctl version` pode sair como `[não verificado]` sem sessão Hyprland, e ele nunca corrige nada (`doctor --fix` está fora).
- Configs em 644 aparecem como `[aviso]` (não guardam segredos); `chmod 600` é opcional e fica com o usuário.
- O idioma `por` do OCR depende de `sudo pacman -S tesseract-data-por`.
- Testes sem rede (exceto 127.0.0.1 no `--online`) e sem Hyprland real; o `doctor` rodou somente leitura no ambiente do usuário.

## Pendências da Fase 4h

- Smoke direto do `grim` no Hyprland real passou para monitor (`-o eDP-1`, escala 0.833, 113.010 bytes, JPEG) e janela ativa (`-g`, escala 0.844, 98.645 bytes, JPEG), sem gravar em disco; `grim` falso e leitor simulado continuam nos testes.
- O `reveal` com captura de imagens rodou de ponta a ponta no Hyprland real em 2026-12-21 com socket e XDG temporários (config do usuário intacta) contra um provider HTTP local falso: visitou o workspace 2, capturou 1 JPEG de 95.832 bytes, entregou `data:image/jpeg;base64` ao provider, restaurou workspace e foco e não deixou bytes em eventos nem no log.
- Em 2026-12-21/22 o mesmo `reveal` rodou no Hyprland real com o gateway local real (`localhost:8080`, protocolo openai-chat), usando config temporária, chave fornecida via ambiente e modelo `hy4-flash-free` (multimodal): visitou o workspace 10, capturou a imagem e o modelo leu o texto `"OMASKY VISAO 4271"` exibido na janela, restaurou o workspace 1 e o foco original, registrou `read_workspace_reveal:10` com risco `dangerous` e não deixou bytes nem chave em eventos ou log.
- Nenhum provider remoto real (OpenAI/Anthropic) foi chamado; serialização e laço foram testados com LLM roteirizado/servidor simulado e agora com o gateway local. A chave do Secret Service do provider `local` configurado segue respondendo 401 (`invalid local API key`) e o modelo padrão `deepseek-v4.1-flash-free` responde 429 de limite gratuito; a configuração do usuário não foi alterada.
- `images = true` é declarativo: o provider pode dizer que aceita e não aceitar o formato; `providers test` não verifica.
- A imagem expõe mais que o OCR (rostos, senhas visíveis); o resumo falado sai pelo Edge TTS mesmo com provider local.

- [x] Agente `browser`, `open_url` e busca/comandos: `web_search` exposta a `browser` e `desktop`; `open_url` (Write/Browser, só URL http/https validada, argv fixo `omarchy launch browser`, sem ecoar endereço); `read_screen` e Grupo A também no `browser`; `omasky agents ask browser` arma o grant de tela e `system` consulta comandos/apps/temas/atalhos do Omarchy (decisão 64). Entregue com testes falsos (policy/core/agents_cli/exemplos); pendências: smoke real de `open_url`/navegador e do agente `browser` no daemon real.

- [x] Missão única Grupos A a D: agir nos apps (`type_text`, `send_shortcut`, `click_text`, `fill_field` via `wtype`/`ydotool`/OCR TSV, confirmação de uso único, recusa de senha/pagamento e conferência), ler melhor (`read_tmux`, `read_page_text`, `tmux_send`, guarda `loginctl`/DPMS, `query` no `read_screen`), `omasky settings get|set|set-key` com editor TOML preservando comentários/backup/atômico, plugin `omasky.settings`, voz local Kokoro + `scripts/kokoro-tts`, medidor de uso (`usage [--json]`), catálogo/adicionar provider (`providers catalog|add`) e `reload` em processo com fallback. Entregue com testes falsos (`cargo test --workspace`, clippy limpio, `qml_logic.py` 32 checks). Pendências: ver "Pendências da missão A-D".

## Pendências da missão A-D

- Smoke real no Hyprland/Wayland: `wtype` (digitar/atalhos) em apps nativos e Electron, clique/preenchimento com `ydotool` + `ydotoold` + `/dev/uinput` (ambiente já configurado: módulo `uinput` em `/etc/modules-load.d/uinput.conf`, regra `/etc/udev/rules.d/80-uinput.rules` com `GROUP="access"` e `ydotool.service` ativo com `/run/user/1000/.ydotool_socket`; falta só o smoke real de clique/preenchimento), foco/restauração por alias, escala/rotação de monitor, OCR TSV com acentos, `loginctl`/DPMS no Hyprland, `wl-paste` primário, `tmux` real e guarda em tela bloqueada/apagada.
- `omasky reload` real no daemon com config nova, erro de config preservando o anterior e reconexão do `events`/overlay; overlay reinicia (pisca).
- Painel `omasky.settings` no Quickshell real (tema, modal remoto, campo mascarado, daemon desligado); `python3 quickshell/omasky.settings/tests/qml_logic.py` cobre a lógica com fake.
- Kokoro real: instalar `kokoro-onnx`, baixar modelo/vozes à parte e rodar `omasky doctor` + `omasky say`; o adaptador `scripts/kokoro-tts` só foi testado com fakes.
- Providers remotos reais (OpenAI/Anthropic/Google/OpenRouter) e `providers add`/`settings set` contra arquivos de config reais; `usage.json` só foi exercitado com arquivo temporário.
- `settings set` em TOML exótico (inline table/multilinha) recusa sem gravar; comentários são preservados só nas linhas editadas e symlink é recusado; backup/hardlink quebram no `rename`.
- `ydotool` com aceleração de ponteiro pode deslocar coordenadas; `wtype` pode ser ignorado por apps; OCR só `eng` e exige correspondência única; `read_page_text` pode expor seleção sensível de app não detectado por classe/termo.
- O `postinstall`/PKGBUILD continua rascunho, não testado com `makepkg` (agora inclui `omasky.settings` e `scripts/kokoro-tts`).
- Frase livre de análise de tela (ex.: "analise o navegador ...") não vira leitura automática: o orchestrator é orientado a pedir uma frase local explícita ("analisa o navegador", "leia a tela", "analisa workspace N"); `ToolLimit`/`Timeout` do turno viram fala fixa sem `Event::Error` (decisão 63).
- Agente `browser` (decisão 64): smoke real de `open_url` e `web_search` pelo navegador, da leitura de tela via `agents ask browser`/`read_screen` com grant e das ações do Grupo A no navegador; o daemon real precisa de `omasky reload` para carregar o agente novo; sem DOM/Playwright/controle de abas além de tela/teclado.
