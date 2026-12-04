# Custom tables

gammity generates the PSI/SI of a stream (PAT, PMT, SDT, a TDT/TOT and the EIT of an EPG source) and of a
multiplex (PAT, PMT, SDT, NIT, TDT/TOT, the merged EIT). With **custom tables** you send tables of your own
next to those, or instead of one of them: a BAT, an AIT for HbbTV, an SDT other, a NIT of your own, a private
table, or a TOT with the offsets of several countries. It is the gammity counterpart of the XML tables of
TSDuck (`tsp -P inject`) and takes TSDuck XML files as they are.

A table is given in one of three forms:

- **JSON** (`table`): a model that maps one to one onto the table syntax of ISO/IEC 13818-1, EN 300 468 and
  TS 102 809. Field names are the syntax names in lower case; descriptors are typed where gammity knows
  them and `generic` (tag plus payload in hexadecimal) for everything else.
- **Binary sections** (`hex` or `base64`): complete sections, one string per section.
- **TSDuck XML**: imported in the dashboard (or with `POST /api/v1/custom-tables/import/tsduck`) and stored as
  JSON.

Whatever the form, gammity computes the CRC of every section and owns the version number: it moves on (modulo
32) whenever the content of the table changes, also across a restart or a reload, so receivers notice every
change and nothing else.

## Where

| Owner | Setting | Needs |
|---|---|---|
| Stream | `processing.psi.custom_tables[]` | `processing.psi.mode: "regenerate"` |
| Multiplex | `custom_tables[]` | |

In the dashboard: the stream's **Processing** tab, section *Program tables*, under **More options**, and the
multiplex's **Delivery** tab, section *Custom tables*. Each table is a row with a switch (send or not), Edit and
Remove. **Add table** opens a JSON editor with a live preview: the decoded table, the sections with their size
and CRC, the bit rate at the interval, or the problem with its place in the table
(`table.services[0].descriptors[1].service_name: is 300 bytes long, at most 255 fit`). Binary sections get a
**Convert to JSON** button. **Import TSDuck XML** adds every table of a file.

## An entry

```json
"processing": { "psi": { "custom_tables": [
  { "name": "Bouquet",
    "interval_ms": 2000,
    "table": { "type": "bat", "bouquet_id": 5,
      "descriptors": [{ "type": "bouquet_name", "bouquet_name": "Example" }],
      "transport_streams": [{ "transport_stream_id": 1001, "original_network_id": 8720, "descriptors": [
        { "type": "service_list", "services": [{ "service_id": 101, "service_type": 25 }] } ] }] } },
  { "name": "HbbTV", "pid": 7936,
    "table": { "type": "ait", "application_type": 16, "applications": [
      { "organization_id": 4660, "application_id": 1, "application_control_code": 1, "descriptors": [
        { "type": "application", "profiles": [{ "application_profile": 0, "version": "1.1.1" }],
          "service_bound": true, "visibility": 3, "application_priority": 1, "transport_protocol_labels": [1] },
        { "type": "application_name", "names": [{ "language_code": "eng", "application_name": "Example" }] },
        { "type": "transport_protocol", "protocol_id": 3, "transport_protocol_label": 1,
          "urls": [{ "base": "http://hbbtv.example.com/" }] },
        { "type": "simple_application_location", "initial_path": "index.html" } ] } ] } },
  { "name": "Private", "pid": 768, "hex": ["80f00d0001c10000aabbccdd00000000"] }
] } }
```

| Key | Meaning |
|---|---|
| `name` | for the dashboard and the logs |
| `enabled` | `false` keeps the table in the config without sending it (default `true`) |
| `pid` | 0..8190. Empty: the standard PID of the type (PAT 0, CAT 1, NIT 16, SDT and BAT 17, EIT 18, TDT and TOT 20). Required for PMT, AIT, generic and binary tables |
| `interval_ms` | 25..60000. Empty: PAT and PMT 100, SDT actual 500, TDT and TOT 5000, EIT schedule 10000, others 2000 |
| `mode` | `add` (default) or `replace`, see below |
| `table` / `hex` / `base64` | the table; exactly one of the three |

### Add or replace

`add` sends the table next to the generated ones. `replace` sends it **instead of** the generated table with the
same identity: the `table_id` alone for the tables a transport stream carries once (PAT, CAT, NIT actual, SDT
actual, TDT, TOT), the `table_id` and its extension for the others (PMT by program number, EIT by service id).
Replacing has to be explicit: a table in `add` mode with the identity of a generated table is a validation error
(`gammity already sends the SDT actual here: set mode to "replace"`). When the config cannot know (a PMT for a
program number that comes from the input), the generated table wins at runtime and the log says why the custom
one is held back. A `replace` table that replaces nothing gives a warning and goes out as an extra table.

The first version of a replacing table follows the version the generated table had, so receivers read it at
once. A replaced PAT or PMT does not follow the program any more: when the input changes its PIDs, your table
does not. Use it when the program is fixed (`set_pnr`, `pid_layout: "normalize"`, a PID map).

### Time tables

A `tdt` or `tot` without `utc_time` carries the clock of the server: gammity writes the time into it at every
repetition. With `utc_time` the time is sent as written.

## Table types

| `type` | `table_id` | Fields |
|---|---|---|
| `pat` | 0x00 | `transport_stream_id`, `network_pid`, `programs[]` (`program_number`, `program_map_pid`) |
| `pmt` | 0x02 | `program_number`, `pcr_pid` (default 8191), `descriptors[]`, `streams[]` (`stream_type`, `elementary_pid`, `descriptors[]`) |
| `cat` | 0x01 | `descriptors[]` |
| `nit` | 0x40, 0x41 | `actual` (default true), `network_id`, `descriptors[]`, `transport_streams[]` (`transport_stream_id`, `original_network_id`, `descriptors[]`) |
| `bat` | 0x4A | `bouquet_id`, `descriptors[]`, `transport_streams[]` |
| `sdt` | 0x42, 0x46 | `actual`, `transport_stream_id`, `original_network_id`, `services[]` (`service_id`, `eit_schedule`, `eit_present_following`, `running_status`, `free_ca_mode`, `descriptors[]`) |
| `eit` | 0x4E..0x6F | `actual`, `schedule` (empty: present/following; 0..15: that schedule table), `service_id`, `transport_stream_id`, `original_network_id`, `last_table_id`, `events[]` (`event_id`, `start_time`, `duration`, `running_status`, `free_ca_mode`, `descriptors[]`) |
| `tdt` | 0x70 | `utc_time` |
| `tot` | 0x73 | `utc_time`, `descriptors[]` |
| `ait` | 0x74 | `application_type`, `test_application_flag`, `descriptors[]`, `applications[]` (`organization_id`, `application_id`, `application_control_code`, `descriptors[]`) |
| `generic_long` | any | `table_id`, `table_id_extension` (default 0xFFFF), `private_indicator` (default true), `sections[]`: the payload of each section in hexadecimal |
| `generic_short` | any | `table_id`, `private_indicator`, `payload` in hexadecimal |

Times are UTC, `YYYY-MM-DD hh:mm:ss`; durations `hh:mm:ss`. `running_status`: 0 undefined, 1 not running,
2 starts in a few seconds, 3 pausing, 4 running, 5 off-air. A present/following EIT holds at most two events: the
present one in section 0 and the following one in section 1 (EN 300 468, TS 101 211). Tables that do not fit one
section are split over sections (PAT, CAT, NIT, BAT, SDT, EIT schedule, AIT); a PMT must fit one section.

### Descriptors

| `type` | Tag | Fields |
|---|---|---|
| `generic` | any | `tag`, `data` (payload in hexadecimal) |
| `registration` | 0x05 | `format_identifier`, `additional_identification_info` (hex) |
| `ca` | 0x09 | `ca_system_id`, `ca_pid`, `private_data` (hex) |
| `iso_639_language` | 0x0A | `languages[]` (`code`, `audio_type`) |
| `network_name` | 0x40 | `network_name` |
| `service_list` | 0x41 | `services[]` (`service_id`, `service_type`) |
| `satellite_delivery_system` | 0x43 | `frequency` (Hz), `orbital_position` (`"19.2"`), `east`, `polarization`, `roll_off`, `modulation_system`, `modulation_type`, `symbol_rate`, `fec_inner` |
| `cable_delivery_system` | 0x44 | `frequency` (Hz), `fec_outer`, `modulation`, `symbol_rate`, `fec_inner` |
| `bouquet_name` | 0x47 | `bouquet_name` |
| `service` | 0x48 | `service_type`, `service_provider_name`, `service_name` |
| `short_event` | 0x4D | `language_code`, `event_name`, `text` |
| `extended_event` | 0x4E | `descriptor_number`, `last_descriptor_number`, `language_code`, `items[]` (`description`, `name`), `text` |
| `component` | 0x50 | `stream_content_ext`, `stream_content`, `component_type`, `component_tag`, `language_code`, `text` |
| `stream_identifier` | 0x52 | `component_tag` |
| `content` | 0x54 | `contents[]` (`content_nibble_level_1`, `content_nibble_level_2`, `user_byte`) |
| `parental_rating` | 0x55 | `countries[]` (`country_code`, `rating`) |
| `local_time_offset` | 0x58 | `regions[]` (`country_code`, `country_region_id`, `local_time_offset` and `next_time_offset` in signed minutes, `time_of_change`) |
| `terrestrial_delivery_system` | 0x5A | `centre_frequency` (Hz), `bandwidth`, `priority`, `time_slicing_indicator`, `mpe_fec_indicator`, `constellation`, `hierarchy_information`, `code_rate_hp_stream`, `code_rate_lp_stream`, `guard_interval`, `transmission_mode`, `other_frequency_flag` |
| `private_data_specifier` | 0x5F | `private_data_specifier` (0x28 EACEM, 0x29 NorDig) |
| `data_broadcast_id` | 0x66 | `data_broadcast_id`, `selector_bytes` (hex) |
| `logical_channel_number` | 0x83 | `services[]` (`service_id`, `logical_channel_number`, `visible_service`); send a `private_data_specifier` of 0x28 before it |
| `application` | 0x00 (AIT) | `profiles[]` (`application_profile`, `version` `"1.1.1"`), `service_bound`, `visibility`, `application_priority`, `transport_protocol_labels[]` |
| `application_name` | 0x01 (AIT) | `names[]` (`language_code`, `application_name`) |
| `transport_protocol` | 0x02 (AIT) | `protocol_id`, `transport_protocol_label`, `urls[]` (`base`, `extensions[]`) for HTTP (3), else `selector_bytes` (hex) |
| `simple_application_location` | 0x15 (AIT) | `initial_path` |

Codes (modulation, FEC, polarization and the like) are the numbers of EN 300 468, as in the bit stream. Text is
written in the default character table (ISO/IEC 6937) when it can be, else in UTF-8.

The preview decodes sections back into this model. A descriptor is only shown by type when encoding that form
gives exactly the same bytes; anything else (an unknown tag, text in another character table) stays `generic`, so
nothing is lost by converting binary sections to JSON.

## TSDuck XML

The import reads the XML format of `tstabcomp` and `tsp -P inject` (`<tsduck>` with tables such as `<PAT>`,
`<SDT>`, `<AIT>`, `<generic_long_table>`): PAT, PMT, CAT, NIT, BAT, SDT, EIT, TDT, TOT, AIT and the two generic
tables, with the descriptors of the table above (by their TSDuck names, for example
`eacem_logical_channel_number_descriptor`) and `<generic_descriptor>`. Defaults follow the TSDuck model: an AIT
without `test_application_flag` is a test application, a cable delivery descriptor without `FEC_outer` uses RS.
A `<metadata PID="..."/>` element sets the PID.

A descriptor or table the import does not know is left out and listed as a warning: gammity cannot encode a
descriptor without knowing its syntax. Write it as `<generic_descriptor tag="...">`, or compile the file with
`tstabcomp -o tables.bin tables.xml` and paste the sections as hexadecimal.

The encoder is checked against sections compiled by TSDuck 3.45 from the same XML
(`crates/gammity-import/tests/fixtures/tsduck`); the tables are byte for byte identical, except that TSDuck packs
the following event of a present/following EIT into section 0.

## Validation

`gammity check` and the dashboard report, with the path of the problem:

- the table does not encode: a missing or invalid field, text longer than 255 bytes, a descriptor longer than 255
  bytes, a PMT that does not fit one section, more than 256 sections, an invalid date;
- binary sections: invalid hexadecimal or base64, a size that does not match `section_length`, sections of other
  tables in one entry;
- the same table (identity, see above) twice in one list;
- a generated table in `add` mode (error) and a `replace` that replaces nothing (warning);
- PIDs: PID 0 only carries the PAT and PID 1 only the CAT; PID 20 only TDT, TOT and stuffing tables; a standard
  table on another PID than its own (warning); a reserved PID 2..15 (warning);
- a stream: custom tables with `psi.mode: "passthrough"`; a PID that also carries a table of the input
  (`psi.nit`, `psi.cat`, `psi.eit` or `psi.tdt` set to `pass`); the SCTE-35 PID or a `pid_map` target;
- a multiplex: PID 18 (it carries the merged EIT), PID 1 with scrambled services, the ECM/EMM range
  0x1F00..0x1FFE with scrambled services, a PID inside a service's PID block; with `pids.mode: "preserve"` a
  warning to keep the PIDs of the streams clear. The custom tables count towards the 20 % SI share of the bitrate.

At runtime a table is held back (with a log line) while its PID carries an elementary stream or a PMT of the
output.

## API

| Request | Answer |
|---|---|
| `POST /api/v1/custom-tables/preview` with one entry as JSON | `table_id`, `table_name`, `extension`, `pid`, `interval_ms`, `bitrate_bps`, `live_time`, `decoded` (the JSON model) and `sections[]` (numbering, size, CRC, hexadecimal); 422 with the path of the problem |
| `POST /api/v1/custom-tables/import/tsduck` with the XML as body | `tables[]` (entries ready for the config) and `warnings[]` |

Both write nothing and need the admin role, like editing the config.
