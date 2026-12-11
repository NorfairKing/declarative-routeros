{ lib
, testers
, declarative-routeros
, routeros-deploy-for
, routeros-vmtest-for
}:
# A deployment as somebody runs one: built by deployFor from a configuration,
# run from another machine, over a network, to a router that is only reachable
# over that network.
# The last configuration it deploys locks that machine out, and nothing but the
# router rolling itself back lets it in again.
let
  examples = ../examples;
  chassis = examples + "/chassis.json";

  # The held router's, which every vm test here sets.
  password = "vmtest-password";
  address = "192.168.99.1";

  deploymentOf = name: routeros-deploy-for {
    inherit name chassis address;
    configuration = examples + "/deployable/${name}.rsc";
    hosts = examples + "/hosts.json";
    export = examples + "/export.rsc";
    record = name;
    username = "admin";
    deployFrom = {
      interface = "ether2";
      ipv4 = { address = "192.168.99.2"; prefixLength = 24; };
    };
    # Short, because the test waits it out, and long enough for an emulated
    # router to import the rest inside it.
    confirmWithin = 90;
  };
  reachable = deploymentOf "reachable";
  locksOut = deploymentOf "locks-out";
  noRest = deploymentOf "no-rest";

  held = lib.getExe (routeros-vmtest-for {
    name = "held";
    # Never imported in this mode, and there has to be one.
    configuration = examples + "/valid/minimal.rsc";
    inherit chassis;
  });

  withPassword = command: "ROUTEROS_SSH_PASSWORD=${password} ${command}";

  # By its settings rather than its command, which waits for a deployment test
  # that a configuration that locks out whatever deployed it fails, as it
  # should.
  deploy = deployment: withPassword "declarative-routeros router --settings ${deployment.settings} --yes --force";
in
testers.runNixOSTest {
  name = "routeros-deadman";

  nodes = {
    # Runs the router, with its second interface on the network the deployer
    # is on, and nothing else of its own there.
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
        };
        # The router lives as long as its input stays open.
        script = "sleep infinity | ${held}";
      };
    };

    deployer = { pkgs, ... }: {
      networking.interfaces.eth1.ipv4.addresses = lib.mkForce [
        { address = "192.168.99.2"; prefixLength = 24; }
      ];
      environment.systemPackages = [ declarative-routeros pkgs.openssh pkgs.sshpass ];
    };
  };

  testScript = ''
    import time

    def download(into):
        deployer.succeed(f"mkdir -p {into}")
        deployer.succeed("${withPassword "declarative-routeros download --username admin ${address} --into"} " + into)
        return deployer.succeed(f"cat {into}/export.rsc")

    def assert_disarmed(export):
        assert "declarative-routeros-deadman" not in export, export

    # The backup holds everything on the router, secrets and all, unencrypted.
    def assert_no_backup():
        count = deployer.succeed("sshpass -p ${password} ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null admin@${address} ':put [:len [/file find name=\"declarative-routeros-rollback.backup\"]]'").strip()
        assert count == "0", f"{count} rollback backups left on the router"

    def wait_for_ssh():
        deployer.wait_until_succeeds("timeout 5 bash -c '</dev/tcp/${address}/22'", timeout=900)

    start_all()

    with subtest("the router comes up on the deployer's network"):
        routerhost.wait_until_succeeds("journalctl -u chr.service | grep -q 'ready for ssh'", timeout=1800)
        # Only what gets the deployer in, so that a router that rolled back
        # from the whole of it can be told from one that did not.
        routerhost.succeed("${withPassword "declarative-routeros reset-into --username admin --port 2222 127.0.0.1 ${reachable.checked}/prefix.rsc"}")
        wait_for_ssh()

    # Before the others, because what it leaves has no rest for a rollback to
    # be told apart by.
    with subtest("a deployment with nothing to import after the reset is confirmed"):
        download("/root/no-rest")
        deployer.succeed("cd /root && ${deploy noRest}")
        assert_disarmed(download("/root/after-no-rest"))
        assert_no_backup()

    with subtest("a deployment that keeps the router reachable is confirmed, and stays"):
        download("/root/reachable")
        deployer.succeed("cd /root && ${deploy reachable}")
        # Past the window, which a router that was not confirmed would have
        # rolled back at.
        time.sleep(150)
        export = download("/root/after-reachable")
        # Comments aside, because an export starts with when it was made, and
        # the keymat provider RouterOS adds when it resets and removes again
        # by itself a while later.
        deployer.succeed("diff -I '^#' -I 'keymat-provider\\|qkd' /root/reachable/export.rsc /root/after-reachable/export.rsc")
        assert "add action=accept chain=input" in export, export
        assert_disarmed(export)
        assert_no_backup()

    with subtest("a deployment that locks out whatever deployed it rolls back"):
        download("/root/locks-out")
        before = deployer.succeed("cat /root/locks-out/*")
        status, output = deployer.execute("cd /root && ${deploy locksOut} 2>&1")
        print(output)
        assert status != 0, "it called a router it cannot reach deployed"
        assert "configuration it had before this deployment" in output, "it stopped without saying the router rolls back"
        assert deployer.succeed("cat /root/locks-out/*") == before, "it recorded a deployment that was rolled back"
        wait_for_ssh()
        export = download("/root/after-locks-out")
        assert "locks-out" not in export, export
        assert "add action=accept chain=input" in export, export
        assert_disarmed(export)
        assert_no_backup()
  '';
}
