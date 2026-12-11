{ linkFarm
, routeros-deploy-for
}:
# What a deployment carries besides the deployment. The checks have examples of
# their own; this is about which of these commands exist when a check has
# something to say, because that is when somebody reaches for one.
let
  examples = ../examples;

  deploymentFor = configuration: routeros-deploy-for {
    name = "selftest";
    inherit configuration;
    hosts = examples + "/hosts.json";
    chassis = examples + "/chassis.json";
    export = examples + "/export.rsc";
    record = "selftest";
    address = "192.168.88.1";
    username = "admin";
    deployFrom = {
      interface = "ether2";
      ipv4 = { address = "192.168.88.2"; prefixLength = 24; };
    };
  };

  # The checker refuses this file, so nothing built from it can be built. What
  # reads the router is not built from it, and that is the whole point: a
  # configuration nobody can deploy is the state you need to read a router in.
  refused = deploymentFor (examples + "/caught-by-check/unknown-verb.rsc");

  # Built from the checked halves alone, so it exists without waiting for the vm
  # test a deployment needs.
  deployable = deploymentFor (examples + "/deployable/reachable.rsc");
in
linkFarm "routeros-deploy-selftest" [
  {
    name = "reads-a-router-whose-configuration-the-checker-refuses";
    path = refused.download;
  }
  {
    name = "asks-a-router-about-both-halves-without-the-vm-test";
    path = deployable.preflight;
  }
  {
    name = "looks-up-a-router-in-its-configuration-without-the-vm-test";
    path = deployable.postflight;
  }
]
