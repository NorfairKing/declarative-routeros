{ routeros-deploy-for
}:
# The deployment test every deployment waits for, run on a configuration that
# keeps the router reachable.
let
  examples = ../examples;
in
(routeros-deploy-for {
  name = "deploytest-selftest";
  configuration = examples + "/deployable/reachable.rsc";
  hosts = examples + "/hosts.json";
  chassis = examples + "/chassis.json";
  export = examples + "/export.rsc";
  record = "deploytest-selftest";
  address = "192.168.99.1";
  username = "admin";
  deployFrom = {
    interface = "ether2";
    ipv4 = { address = "192.168.99.2"; prefixLength = 24; };
  };
}).deploytested
