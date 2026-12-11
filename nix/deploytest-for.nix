{ lib
, testers
, writeText
, declarative-routeros
, routeros-vmtest-for
}:
# One router's deployment, run against a vm standing in for that router, from
# another machine on the network it is deployed from.
# Deploying twice is what asks the question no other check can: whether the
# router, once it has the configuration, still lets the next deployment in.
# The first takes it from the half that gets you back in to all of it, the
# second deploys onto all of it.
{ name
, chassis
  # The settings of the deployment under test, with the halves this test
  # deploys in place of its own.
, settings
  # Its half that gets you back in, which is what the vm is first reset into.
, prefix
, address
, username
, port
  # Which interface of the chassis the deploying machine is plugged into, and
  # the address it has there.
, deployFrom
}:
let
  described = builtins.fromJSON (builtins.readFile chassis);

  # [check:tag DeployTestTap] The first interface is how the host reaches
  # the vm before it has a configuration, so the deploying machine cannot be
  # plugged into it.
  tapIndex = lib.lists.findFirstIndex (i: i == deployFrom.interface) null described.interfaces;

  # The held router's.
  password = "vmtest-password";

  held = lib.getExe (routeros-vmtest-for {
    name = "${name}-held";
    # Never imported in this mode, and there has to be one.
    configuration = writeText "${name}-held.rsc" "";
    inherit chassis;
  });

  withPassword = command: "ROUTEROS_SSH_PASSWORD=${password} ${command}";
  deploy = withPassword "${lib.getExe declarative-routeros} router --settings ${settings} --yes --force";
in
assert lib.assertMsg (tapIndex != null)
  "deploytestFor: ${name} is deployed from ${deployFrom.interface}, which ${chassis} does not have";
assert lib.assertMsg (tapIndex != 0)
  "deploytestFor: ${name} is deployed from ${deployFrom.interface}, the first interface, which the vm keeps for itself";
testers.runNixOSTest {
  name = "routeros-deploytest-${name}";

  nodes = {
    routerhost = {
      virtualisation = {
        memorySize = 2048;
        cores = 4;
      };
      networking = {
        interfaces = {
          eth1 = {
            ipv4.addresses = lib.mkForce [ ];
            ipv6.addresses = lib.mkForce [ ];
          };
          chr-lan = {
            virtual = true;
            virtualType = "tap";
          };
        };
        bridges.br0.interfaces = [ "eth1" "chr-lan" ];
      };
      environment.systemPackages = [ declarative-routeros ];
      systemd.services.chr = {
        wantedBy = [ "multi-user.target" ];
        requires = [ "chr-lan-netdev.service" ];
        after = [ "chr-lan-netdev.service" ];
        environment = {
          VMTEST_HOLD = "1";
          # Only for setting the router up, from this machine.
          VMTEST_SSHPORT = "2222";
          VMTEST_TAP = "chr-lan";
          VMTEST_TAP_INDEX = toString tapIndex;
        };
        # The router lives as long as its input stays open.
        script = "sleep infinity | ${held}";
      };
    };

    deployer = {
      networking.interfaces.eth1 = {
        ipv4.addresses = lib.mkForce [ deployFrom.ipv4 ];
        ipv6.addresses = lib.mkForce [ ];
      };
      environment.systemPackages = [ declarative-routeros ];
    };
  };

  testScript = ''
    def wait_for_ssh():
        deployer.wait_until_succeeds("timeout 5 bash -c '</dev/tcp/${address}/${toString port}'", timeout=900)

    def download(into):
        deployer.succeed(f"mkdir -p {into}")
        deployer.succeed("${withPassword "declarative-routeros download --username ${username} --port ${toString port} ${address} --into"} " + into)
        return deployer.succeed(f"cat {into}/export.rsc")

    start_all()

    with subtest("the router comes up with only the half that gets you back in"):
        routerhost.wait_until_succeeds("journalctl -u chr.service | grep -q 'ready for ssh'", timeout=1800)
        routerhost.succeed("${withPassword "declarative-routeros reset-into --username admin --port 2222 127.0.0.1 ${prefix}"}")
        wait_for_ssh()

    with subtest("deploying all of it onto that half is confirmed"):
        deployer.succeed("mkdir -p /root/record && cd /root && ${deploy}")
        first = download("/root/first")

    with subtest("deploying it again onto all of it is confirmed"):
        deployer.succeed("cd /root && ${deploy}")
        second = download("/root/second")

    with subtest("the router is left with the same configuration both times"):
        # Comments aside, because an export starts with when it was made, and
        # the keymat provider RouterOS adds when it resets and removes again
        # by itself a while later.
        deployer.succeed("diff -I '^#' -I 'keymat-provider\\|qkd' /root/first/export.rsc /root/second/export.rsc")
        assert "declarative-routeros-deadman" not in second, second
  '';
}
