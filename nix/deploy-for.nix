{ lib
, runCommand
, makeWrapper
, writeText
, declarative-routeros
, routeros-check
, routeros-checked-for
, routeros-vmtest-check-for
, routeros-deploytest-for
}:
# One router's deployment: the tool, told which router. Everything it does is in
# ../declarative-routeros/src/commands.
#
#   nix run .#deploy-<name>              applies the configuration
#   nix run .#deploy-<name> -- --force   applies it to a router a deployment
#                                       left half way
#   nix run .#deploy-<name>.download     reads the router into the record
#   nix run .#deploy-<name>.preflight    asks the router whether it can compile
#                                       both halves, changing nothing
#   nix run .#deploy-<name>.postflight   says which commands of the
#                                       configuration the record does not have
#   nix run .#deploy-<name>.import-rest  finishes a deployment that stopped
#
# Reading the router is built from no configuration, which is what makes it the
# way back from a router the checks no longer answer for. The same action on the
# deployment itself knows where the halves are, so it only exists for a
# configuration that checked out.
{ name
  # Not pre-checked: `checked` below is what checks it.
, configuration
  # A nix list, or a path to the JSON one.
, hosts
, chassis
  # A verbose export says which words the router accepts, whatever RouterOS it
  # is running, which no vm can promise.
, export
  # Where the deployment writes what the router says about itself afterwards,
  # relative to wherever it is run from.
, record
, address
, username
, port ? 22
  # Seconds the router waits, from when it comes back up after the reset, for
  # the deployment to reach it again, before it rolls itself back to the
  # configuration it had before. Importing the configuration counts against
  # it. Null deploys without that.
, confirmWithin ? 300
  # Which interface of the chassis this is deployed from, and the IPv4 address
  # the deploying machine has there, as {interface, ipv4 = {address,
  # prefixLength}}.
  # The deployment test plugs a machine in there and deploys from it.
, deployFrom
}:
let
  # The checker writes no halves for a file it has anything to say about.
  checked = routeros-checked-for { inherit name configuration hosts chassis export; };

  # Built before a command that writes to the router exists, and not referred to
  # by it: no deployment exists for a file RouterOS refused.
  vmtested = routeros-vmtest-check-for {
    inherit name chassis;
    configuration = "${checked}/configuration.rsc";
  };

  # One command per action, so what a stopped deployment sends you to is a
  # thing to run rather than flags to reassemble.
  commandFor = { suffix ? "", flags, description, afterChecks ? [ ], passthru ? { } }:
    let
      program = "deploy-${name}${suffix}";
    in
    runCommand program
      {
        inherit passthru;
        # Named in the derivation rather than used in the build, which is what
        # makes nix build them first: a check is something that has to have
        # passed, not something the command then has to carry around.
        requiredChecks = afterChecks;
        nativeBuildInputs = [ makeWrapper ];
        meta = {
          inherit description;
          mainProgram = program;
        };
      } ''
      makeWrapper ${lib.getExe declarative-routeros} "$out/bin/${program}" \
        --add-flags ${lib.escapeShellArg (lib.escapeShellArgs flags)}
    '';

  # Which router and as whom, which is all it takes to read one: no settings
  # file, no halves, nothing a check had to write first.
  downloadCommand = commandFor {
    suffix = "-download";
    flags = [ "download" "--into" record "--username" username "--port" (toString port) address ];
    description = "Read what ${name} says about itself into the record the checks read";
  };

  # Given a verbose export, which a deployment has just recorded.
  postflightCheck = runCommand "${name}-postflight-check"
    {
      nativeBuildInputs = [ makeWrapper ];
      meta.mainProgram = "${name}-postflight-check";
    } ''
    makeWrapper ${lib.getExe' routeros-check "routeros-postflight"} "$out/bin/${name}-postflight-check" \
      --add-flags ${lib.escapeShellArg "--configuration ${checked}/configuration.rsc"}
  '';

  settingsWith = { prefix, recordInto }: writeText "${name}-router.json" (builtins.toJSON {
    inherit name username address port confirmWithin prefix recordInto;
    rest = "${checked}/rest.rsc";
    checkedAgainst = export;
    # A whole command rather than something to assemble: this is what a
    # deployment that found the router changed sends you to.
    downloadWith = lib.getExe downloadCommand;
    postflightWith = lib.getExe postflightCheck;
  });

  settings = settingsWith {
    prefix = "${checked}/prefix.rsc";
    recordInto = record;
  };

  # [check:tag ChassisNames] A vm calls its interfaces ether1..etherN whatever
  # it stands in for, and every reset names them that way again, so the half
  # a deployment resets into names them after the chassis first.
  # Only in the test: the router itself has its own names to come back with.
  renamedPrefix = writeText "${name}-deploytest-prefix.rsc" (lib.concatStrings [
    "/interface ethernet\n"
    (lib.concatStrings (lib.imap1
      (i: want: lib.optionalString (want != "ether${toString i}")
        "set [ find default-name=ether${toString i} ] name=${want}\n")
      (builtins.fromJSON (builtins.readFile chassis)).interfaces))
    (builtins.readFile "${checked}/prefix.rsc")
  ]);

  # Not run before itself: it runs the deployment, with the halves it deploys
  # to a vm in place of the router's own.
  deploytested = routeros-deploytest-for {
    inherit name chassis address username port deployFrom;
    prefix = renamedPrefix;
    settings = settingsWith {
      prefix = renamedPrefix;
      recordInto = "record";
    };
  };
in
commandFor {
  flags = [ "router" "--settings" "${settings}" ];
  description = "Apply ${name}'s configuration, in the two halves that keep it reachable";
  afterChecks = [ vmtested deploytested ];
  passthru = {
    inherit checked vmtested deploytested settings;

    download = downloadCommand;

    # The same question a deployment asks before it changes anything, about the
    # same halves, without the vm test a deployment waits for.
    preflight = commandFor {
      suffix = "-preflight";
      flags = [ "preflight" "--username" username "--port" (toString port) address "${checked}/prefix.rsc" "${checked}/rest.rsc" ];
      description = "Ask ${name} whether it can compile both halves, without changing it";
    };

    # The record as the last deployment or .download left it, so this asks the
    # router nothing: to look up the router as it is now, download it first.
    postflight = runCommand "deploy-${name}-postflight"
      {
        nativeBuildInputs = [ makeWrapper ];
        meta = {
          description = "Say which commands of ${name}'s configuration its record does not have";
          mainProgram = "deploy-${name}-postflight";
        };
      } ''
      makeWrapper ${lib.getExe postflightCheck} "$out/bin/deploy-${name}-postflight" \
        --add-flags ${lib.escapeShellArg "${record}/export-verbose.rsc"}
    '';

    import-rest = commandFor {
      suffix = "-import-rest";
      flags = [ "router" "--settings" "${settings}" "import-rest" ];
      description = "Import the second half onto ${name} as it is, without resetting it";
      afterChecks = [ vmtested deploytested ];
    };
  };
}
