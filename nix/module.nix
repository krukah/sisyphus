# nix-darwin module: a launchd agent that works through each listed repo's
# TASKS.md with pi and a local Ollama model, around the clock.
#
#   TASKS.md item -> plan (subtasks) -> for each: implement -> verify -> commit
#
# Every step runs in a fresh OrbStack container (../sandbox) that sees only
# sisyphus's own clone of the repo. Progress is checkpointed in SQLite, so a
# crash or reboot resumes the subtask it was on. Each pi run is a new process
# with no session: the only memory between steps is the plan, the commits, and
# the last verifier error.
#
# Sisyphus never touches your checkout's working tree and never pushes to
# GitHub. Finished tasks land on a `sisyphus` branch in your checkout; failures
# are in <stateDir>/FAILED.md. `sisyphus status` shows where it is.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.sisyphus;

  # pi inside the sandbox: only sisyphus's model, reached via the Mac.
  modelId = lib.removePrefix "ollama/" cfg.model;
  piModels = pkgs.writeText "sisyphus-pi-models.json" (
    lib.toJSON {
      providers.ollama = {
        name = "Ollama (host)";
        baseUrl = "http://host.docker.internal:11434/v1";
        api = "openai-completions";
        apiKey = "ollama";
        models = [
          {
            id = modelId;
            reasoning = false;
            input = [ "text" ];
            inherit (cfg) contextWindow;
          }
        ];
      };
    }
  );

  context = builtins.path {
    path = ../sandbox;
    name = "sisyphus-sandbox";
  };
  buildArgs = {
    RUST_VERSION = cfg.rustVersion;
    PI_VERSION = cfg.piVersion;
  };
  # Changes whenever the Dockerfile, verify.sh or a pin does, so `sisyphus`
  # rebuilds the image (and starts fresh toolchain volumes) by itself.
  tag = "sisyphus:${
    lib.substring 0 12 (lib.hashString "sha256" "${context}${lib.toJSON buildArgs}")
  }";

  repo = lib.types.submodule (
    { config, ... }: {
      options = {
        path = lib.mkOption {
          type = lib.types.str;
          example = "/Users/me/Code/project";
          description = "Your checkout. Sisyphus clones it and pushes finished work back as the `sisyphus` branch.";
        };
        name = lib.mkOption {
          type = lib.types.str;
          default = baseNameOf config.path;
          defaultText = lib.literalExpression "baseNameOf path";
        };
        base = lib.mkOption {
          type = lib.types.str;
          default = "main";
          description = "Branch to start from and read TASKS.md on.";
        };
      };
    }
  );
in
{
  options.services.sisyphus = {
    enable = lib.mkEnableOption "sisyphus, the around-the-clock coding loop (needs Ollama and OrbStack)";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "sisyphus.packages.\${system}.default";
    };

    user = lib.mkOption {
      type = lib.types.str;
      description = "macOS user the agent runs as; its OrbStack and Ollama are the ones used.";
    };

    home = lib.mkOption {
      type = lib.types.str;
      default = "/Users/${cfg.user}";
      defaultText = lib.literalExpression ''"/Users/''${user}"'';
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.home}/.local/state/sisyphus";
      defaultText = lib.literalExpression ''"''${home}/.local/state/sisyphus"'';
      description = "SQLite checkpoint, FAILED.md, attempt logs and the repos' sisyphus clones.";
    };

    rustVersion = lib.mkOption {
      type = lib.types.str;
      example = "1.100.1";
      description = "rustup toolchain installed in the sandbox. Match the host's.";
    };

    piVersion = lib.mkOption {
      type = lib.types.str;
      default = pkgs.pi-coding-agent.version;
      defaultText = lib.literalExpression "pkgs.pi-coding-agent.version";
      description = "pi version installed in the sandbox.";
    };

    repos = lib.mkOption {
      type = lib.types.listOf repo;
      default = [ ];
      description = "Repos with a TASKS.md (`- [ ] …` lines) for sisyphus to work through.";
    };

    model = lib.mkOption {
      type = lib.types.str;
      default = "ollama/qwen3-coder:30b";
      description = "pi model, as `ollama/<name>`; the host's Ollama must have it pulled.";
    };

    contextWindow = lib.mkOption {
      type = lib.types.ints.positive;
      default = 65536;
      description = "Context pi assumes. qwen3-coder:30b handles 256k, but every 32k costs ~3 GB of KV cache.";
    };

    maxAttempts = lib.mkOption {
      type = lib.types.ints.positive;
      default = 3;
      description = "Failed tries per subtask (or plan) before the task is rolled back and logged to FAILED.md.";
    };

    maxSubtasks = lib.mkOption {
      type = lib.types.ints.positive;
      default = 8;
    };

    breaker = {
      failures = lib.mkOption {
        type = lib.types.ints.positive;
        default = 4;
        description = "Tasks failing in a row before sisyphus pauses and notifies.";
      };
      pauseMinutes = lib.mkOption {
        type = lib.types.ints.positive;
        default = 60;
      };
    };

    timeoutMinutes = {
      plan = lib.mkOption {
        type = lib.types.ints.positive;
        default = 5; # one model call, no tools
      };
      implement = lib.mkOption {
        type = lib.types.ints.positive;
        default = 45;
      };
      verify = lib.mkOption {
        type = lib.types.ints.positive;
        default = 40;
      };
    };

    container = {
      cpus = lib.mkOption {
        type = lib.types.str;
        default = "8";
      };
      memory = lib.mkOption {
        type = lib.types.str;
        default = "12g";
        description = "Per container. OrbStack's VM must fit in what the GPU leaves.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = lib.hasPrefix "ollama/" cfg.model;
        message = "services.sisyphus.model (${cfg.model}) must be ollama/<model>.";
      }
    ];

    environment.systemPackages = [ cfg.package ];

    environment.etc."sisyphus/config.json".text = lib.toJSON {
      inherit (cfg) stateDir;
      image = { inherit tag context buildArgs; };
      inherit piModels;
      inherit (cfg) model maxAttempts maxSubtasks;
      ollama = "127.0.0.1:11434";
      breakerFailures = cfg.breaker.failures;
      breakerPauseSecs = cfg.breaker.pauseMinutes * 60;
      idleSecs = 300;
      timeouts = lib.mapAttrs (_: m: m * 60) cfg.timeoutMinutes;
      inherit (cfg) container;
      inherit (cfg) repos;
    };

    # Starts at login, restarts if it dies (at most once a minute). It waits by
    # itself for OrbStack and Ollama to come up. Log: ~/Library/Logs/sisyphus.log
    launchd.user.agents.sisyphus.serviceConfig = {
      ProgramArguments = [
        (lib.getExe cfg.package)
        "run"
      ];
      RunAtLoad = true;
      KeepAlive = true;
      ThrottleInterval = 60;
      # It only waits on containers and the GPU; keep it off the P-cores.
      ProcessType = "Background";
      EnvironmentVariables.PATH = lib.concatStringsSep ":" [
        "${pkgs.git}/bin"
        "/usr/local/bin" # OrbStack's docker
        "${cfg.home}/.orbstack/bin"
        "/usr/bin"
        "/bin"
      ];
      StandardOutPath = "${cfg.home}/Library/Logs/sisyphus.log";
      StandardErrorPath = "${cfg.home}/Library/Logs/sisyphus.log";
    };
  };
}
