# aoe-sandbox: Docker image for Agent of Empires sandbox sessions
# This image provides Claude Code, OpenCode, Mistral Vibe, Hermes, Codex CLI, Gemini CLI, Antigravity CLI, Cursor CLI, Copilot CLI, Pi, OMP, Kiro CLI, Qwen Code, Kimi Code, and Prime Agent in an isolated environment

FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive

ARG CLAUDE_INSTALLER_SHA256
ARG OMP_INSTALLER_SHA256
ARG OPENCODE_INSTALLER_SHA256
ARG HERMES_INSTALLER_SHA256
ARG ANTIGRAVITY_INSTALLER_SHA256
ARG VIBE_INSTALLER_SHA256
ARG CURSOR_INSTALLER_SHA256
ARG KIRO_INSTALLER_SHA256
ARG KIMI_INSTALLER_SHA256
ARG PRIME_AGENT_INSTALLER_SHA256

RUN apt-get update && apt-get install -y --no-install-recommends \
    curl \
    git \
    build-essential \
    ca-certificates \
    gnupg \
    jq \
    python3 \
    openssh-client \
    ripgrep \
    fzf \
    unzip \
    zstd \
    && rm -rf /var/lib/apt/lists/*

# Install Node.js (required for Codex CLI). APT verifies packages from this
# repository with its signing key rather than executing its setup script.
RUN curl --proto '=https' -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key \
        -o /tmp/nodesource-repo.gpg.key \
    && gpg --dearmor --output /usr/share/keyrings/nodesource.gpg /tmp/nodesource-repo.gpg.key \
    && rm /tmp/nodesource-repo.gpg.key \
    && echo "deb [signed-by=/usr/share/keyrings/nodesource.gpg] https://deb.nodesource.com/node_22.x nodistro main" > /etc/apt/sources.list.d/nodesource.list \
    && apt-get update \
    && apt-get install -y nodejs \
    && rm -rf /var/lib/apt/lists/*

# Run as root - IS_SANDBOX=1 allows Claude Code to use --dangerously-skip-permissions
WORKDIR /root

# Install Claude Code CLI (official installer)
RUN test -n "$CLAUDE_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://claude.ai/install.sh -o /tmp/install-claude.sh \
    && echo "$CLAUDE_INSTALLER_SHA256  /tmp/install-claude.sh" | sha256sum --check --status \
    && bash /tmp/install-claude.sh \
    && rm /tmp/install-claude.sh
ENV PATH="/root/.local/bin:${PATH}"

# Install Oh My Pi (OMP) using its official prebuilt-binary installer
RUN test -n "$OMP_INSTALLER_SHA256" \
    && curl -fsSL https://omp.sh/install -o /tmp/install-omp.sh \
    && echo "$OMP_INSTALLER_SHA256  /tmp/install-omp.sh" | sha256sum --check --status \
    && sh /tmp/install-omp.sh \
    && rm /tmp/install-omp.sh

# Install OpenCode
RUN test -n "$OPENCODE_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://opencode.ai/install -o /tmp/install-opencode.sh \
    && echo "$OPENCODE_INSTALLER_SHA256  /tmp/install-opencode.sh" | sha256sum --check --status \
    && bash /tmp/install-opencode.sh \
    && rm /tmp/install-opencode.sh
ENV PATH="/root/.opencode/bin:${PATH}"

# Install Hermes (NousResearch/hermes-agent)
# --skip-setup avoids the interactive wizard; the FHS-style root install
# places `hermes` at /usr/local/bin and leaves config under /root/.hermes.
RUN test -n "$HERMES_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://raw.githubusercontent.com/NousResearch/hermes-agent/main/scripts/install.sh -o /tmp/install-hermes.sh \
    && echo "$HERMES_INSTALLER_SHA256  /tmp/install-hermes.sh" | sha256sum --check --status \
    && bash /tmp/install-hermes.sh --skip-setup \
    && rm /tmp/install-hermes.sh

# Install Codex CLI (OpenAI)
RUN npm install -g @openai/codex

# Install Gemini CLI (Google)
RUN npm install -g @google/gemini-cli

# Install Antigravity CLI (Google)
RUN test -n "$ANTIGRAVITY_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://antigravity.google/cli/install.sh -o /tmp/install-antigravity.sh \
    && echo "$ANTIGRAVITY_INSTALLER_SHA256  /tmp/install-antigravity.sh" | sha256sum --check --status \
    && bash /tmp/install-antigravity.sh \
    && rm /tmp/install-antigravity.sh

# Install Mistral Vibe
RUN test -n "$VIBE_INSTALLER_SHA256" \
    && curl --proto '=https' -LsSf https://mistral.ai/vibe/install.sh -o /tmp/install-vibe.sh \
    && echo "$VIBE_INSTALLER_SHA256  /tmp/install-vibe.sh" | sha256sum --check --status \
    && bash /tmp/install-vibe.sh \
    && rm /tmp/install-vibe.sh
ENV PATH="/root/.vibe/bin:${PATH}"

# Install Cursor CLI
RUN test -n "$CURSOR_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://cursor.com/install -o /tmp/install-cursor.sh \
    && echo "$CURSOR_INSTALLER_SHA256  /tmp/install-cursor.sh" | sha256sum --check --status \
    && bash /tmp/install-cursor.sh \
    && rm /tmp/install-cursor.sh

# Install Copilot CLI (GitHub)
RUN npm install -g @github/copilot

# Install Pi (pi.dev). The pi-acp adapter (installed below alongside other
# structured view ACP adapters) shells out to the `pi` binary that this package
# provides, so the two packages are paired.
RUN npm install -g @earendil-works/pi-coding-agent

# Install Kiro CLI (AWS)
RUN test -n "$KIRO_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://cli.kiro.dev/install -o /tmp/install-kiro.sh \
    && echo "$KIRO_INSTALLER_SHA256  /tmp/install-kiro.sh" | sha256sum --check --status \
    && bash /tmp/install-kiro.sh \
    && rm /tmp/install-kiro.sh

# Install Qwen Code (Alibaba / QwenLM)
RUN npm install -g @qwen-code/qwen-code

# Install Kimi Code (Moonshot AI). Ships its own native ACP server
# (`kimi acp`), so no separate adapter is needed below. Install to
# /usr/local (binary at /usr/local/bin/kimi) rather than the default
# ~/.kimi-code/bin: the aoe sandbox bind-mounts the host's ~/.kimi-code
# config over /root/.kimi-code, which would otherwise shadow the binary.
RUN test -n "$KIMI_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://code.kimi.com/kimi-code/install.sh -o /tmp/install-kimi.sh \
    && echo "$KIMI_INSTALLER_SHA256  /tmp/install-kimi.sh" | sha256sum --check --status \
    && KIMI_INSTALL_DIR=/usr/local KIMI_NO_MODIFY_PATH=1 bash /tmp/install-kimi.sh \
    && rm /tmp/install-kimi.sh

# Install native Prime Agent. The installer verifies the release tarball and
# places its binary in ~/.local/bin, already on PATH above. The configuration
# mount at /root/.prime/agent does not shadow the installation.
RUN test -n "$PRIME_AGENT_INSTALLER_SHA256" \
    && curl --proto '=https' -fsSL https://app.primeintellect.ai/prime-agent/install.sh -o /tmp/install-prime-agent.sh \
    && echo "$PRIME_AGENT_INSTALLER_SHA256  /tmp/install-prime-agent.sh" | sha256sum --check --status \
    && sh /tmp/install-prime-agent.sh \
    && command -v prime-agent \
    && rm /tmp/install-prime-agent.sh

# Install ACP adapters used by `aoe`'s structured view mode when the session is
# sandboxed. The structured view runner `docker exec`s these by their bare binary
# name (see `src/acp/agent_registry.rs`); if they aren't present in
# the image the agent process exits with status 127 and the ACP handshake
# times out. The list mirrors the npm-distributed adapters in
# `src/acp/install_hints.rs`; native adapters (`opencode acp`,
# `gemini --acp`, `vibe-acp`) are already provided by their respective
# CLIs above.
RUN npm install -g \
    @agentclientprotocol/claude-agent-acp@^0.82.0 \
    @agentclientprotocol/codex-acp@latest \
    pi-acp

# Create directories for credential mounts
RUN mkdir -p /root/.claude \
    /root/.config/opencode \
    /root/.local/share/opencode \
    /root/.hermes \
    /root/.vibe \
    /root/.codex \
    /root/.gemini \
    /root/.gemini/antigravity-cli \
    /root/.cursor \
    /root/.copilot \
    /root/.pi \
    /root/.omp \
    /root/.factory \
    /root/.kiro \
    /root/.qwen \
    /root/.kimi-code \
    /root/.prime/agent \
    /root/.ssh

# Allow Claude Code to use --dangerously-skip-permissions as root
ENV IS_SANDBOX=1

# Set working directory
WORKDIR /workspace

# Default command - keep container running for docker exec
CMD ["sleep", "infinity"]
