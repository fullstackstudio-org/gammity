-- Astra 4 style configuration script (synthetic example)
log.set({ debug = false, filename = "/var/log/astra.log" })

local mcast = "239.255.50.1"

-- satellite tuner
sat = dvb_tune({
    type = "S2",
    adapter = 0,
    tp = "12515:H:22000",
    lnb = "9750:10600:11700",
    diseqc = 1,
})

terr = dvb_tune({ type = "T", adapter = 1, frequency = 506, bandwidth = "8MHz" })

oscam = newcamd({
    name = "oscam",
    host = "198.51.100.30",
    port = 15000,
    user = "astra",
    pass = "example-pass",
    key = "0102030405060708091011121314",
})

make_channel({
    name = "Channel A",
    input = { "dvb://sat#pnr=1001&cam=oscam" },
    output = { "udp://239.255.50.10:1234#ttl=4" },
})

make_channel({
    name = "Channel B",
    input = { "dvb://terr#pnr=2001", "udp://" .. mcast .. ":1234" },
    output = { "udp://239.255.50.11:1234" },
})

make_stream {
    name = "Channel C",
    input = { "udp://" .. "239.255.50.2:1234" },
}

make_t2mi_decap({ name = "t2mi", input = "dvb://sat", plp = 0 })

function make_many(list)
    for _, item in ipairs(list) do
        make_channel(item)
    end
end
