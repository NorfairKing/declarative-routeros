# Only what the half paired with the reset holds, so the rest is empty and a
# deployment resets into this and imports nothing after it. The dhcp client on
# ether1 is the CHR's own, as in the reachable example.
/interface bridge
add name=lan
/interface bridge port
add bridge=lan interface=ether2
add bridge=lan interface=ether3
/ip address
add address=192.168.99.1/24 interface=lan network=192.168.99.0
/ip pool
add name=pool0 ranges=192.168.99.2-192.168.99.254
/ip dhcp-server
add address-pool=pool0 interface=lan name=dhcp1
/ip dhcp-server network
add address=192.168.99.0/24 gateway=192.168.99.1
# In the half that is paired with the reset, along with the dhcp server that
# hands them out, which is what this example is here to hold still.
/ip dhcp-server lease
add address=192.168.99.10 mac-address=aa:aa:aa:aa:aa:aa server=dhcp1 comment="the one that is expected here"
add address=192.168.99.11 mac-address=bb:bb:bb:bb:bb:bb server=dhcp1 comment="and another"
