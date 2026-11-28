/*
 * Layout facts of the Linux DVB UAPI, printed as "name value" lines. tests/uapi_layout.rs
 * compiles this against the installed kernel headers and compares every line with the
 * hand-written definitions in src/uapi.rs. Not part of the build.
 */
#include <stddef.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <linux/dvb/ca.h>
#include <linux/dvb/dmx.h>
#include <linux/dvb/frontend.h>

#define FACT(name, value) printf("%s %lu\n", name, (unsigned long)(value))

int main(void)
{
    FACT("sizeof_dvb_frontend_info", sizeof(struct dvb_frontend_info));
    FACT("offsetof_dvb_frontend_info_type", offsetof(struct dvb_frontend_info, type));
    FACT("offsetof_dvb_frontend_info_frequency_min", offsetof(struct dvb_frontend_info, frequency_min));
    FACT("offsetof_dvb_frontend_info_caps", offsetof(struct dvb_frontend_info, caps));
    FACT("sizeof_dvb_diseqc_master_cmd", sizeof(struct dvb_diseqc_master_cmd));
    FACT("offsetof_dvb_diseqc_master_cmd_msg_len", offsetof(struct dvb_diseqc_master_cmd, msg_len));
    FACT("sizeof_dmx_pes_filter_params", sizeof(struct dmx_pes_filter_params));
    FACT("offsetof_dmx_pes_filter_params_input", offsetof(struct dmx_pes_filter_params, input));
    FACT("offsetof_dmx_pes_filter_params_flags", offsetof(struct dmx_pes_filter_params, flags));
    FACT("sizeof_dtv_property", sizeof(struct dtv_property));
    FACT("offsetof_dtv_property_u", offsetof(struct dtv_property, u));
    FACT("offsetof_dtv_property_result", offsetof(struct dtv_property, result));
    FACT("sizeof_dtv_property_u", sizeof(((struct dtv_property *)0)->u));
    FACT("offsetof_dtv_property_u_buffer_len", offsetof(struct dtv_property, u.buffer.len) - offsetof(struct dtv_property, u));
    FACT("sizeof_dtv_stats", sizeof(struct dtv_stats));
    FACT("sizeof_dtv_fe_stats", sizeof(struct dtv_fe_stats));
    FACT("sizeof_dtv_properties", sizeof(struct dtv_properties));
    FACT("offsetof_dtv_properties_props", offsetof(struct dtv_properties, props));

    FACT("FE_GET_INFO", FE_GET_INFO);
    FACT("FE_DISEQC_SEND_MASTER_CMD", FE_DISEQC_SEND_MASTER_CMD);
    FACT("FE_DISEQC_SEND_BURST", FE_DISEQC_SEND_BURST);
    FACT("FE_SET_TONE", FE_SET_TONE);
    FACT("FE_SET_VOLTAGE", FE_SET_VOLTAGE);
    FACT("FE_ENABLE_HIGH_LNB_VOLTAGE", FE_ENABLE_HIGH_LNB_VOLTAGE);
    FACT("FE_READ_STATUS", FE_READ_STATUS);
    FACT("FE_READ_BER", FE_READ_BER);
    FACT("FE_READ_SIGNAL_STRENGTH", FE_READ_SIGNAL_STRENGTH);
    FACT("FE_READ_SNR", FE_READ_SNR);
    FACT("FE_READ_UNCORRECTED_BLOCKS", FE_READ_UNCORRECTED_BLOCKS);
    FACT("FE_SET_PROPERTY", FE_SET_PROPERTY);
    FACT("FE_GET_PROPERTY", FE_GET_PROPERTY);
    FACT("DMX_START", DMX_START);
    FACT("DMX_STOP", DMX_STOP);
    FACT("DMX_SET_PES_FILTER", DMX_SET_PES_FILTER);
    FACT("DMX_SET_BUFFER_SIZE", DMX_SET_BUFFER_SIZE);
    FACT("CA_RESET", CA_RESET);
    FACT("CA_GET_SLOT_INFO", CA_GET_SLOT_INFO);
    FACT("CA_CI_LINK", CA_CI_LINK);
    FACT("CA_CI_MODULE_PRESENT", CA_CI_MODULE_PRESENT);
    FACT("CA_CI_MODULE_READY", CA_CI_MODULE_READY);
    FACT("sizeof_ca_slot_info", sizeof(struct ca_slot_info));
    FACT("offsetof_ca_slot_info_flags", offsetof(struct ca_slot_info, flags));

    FACT("DTV_TUNE", DTV_TUNE);
    FACT("DTV_CLEAR", DTV_CLEAR);
    FACT("DTV_FREQUENCY", DTV_FREQUENCY);
    FACT("DTV_MODULATION", DTV_MODULATION);
    FACT("DTV_BANDWIDTH_HZ", DTV_BANDWIDTH_HZ);
    FACT("DTV_INVERSION", DTV_INVERSION);
    FACT("DTV_SYMBOL_RATE", DTV_SYMBOL_RATE);
    FACT("DTV_INNER_FEC", DTV_INNER_FEC);
    FACT("DTV_PILOT", DTV_PILOT);
    FACT("DTV_ROLLOFF", DTV_ROLLOFF);
    FACT("DTV_DELIVERY_SYSTEM", DTV_DELIVERY_SYSTEM);
    FACT("DTV_API_VERSION", DTV_API_VERSION);
    FACT("DTV_CODE_RATE_HP", DTV_CODE_RATE_HP);
    FACT("DTV_CODE_RATE_LP", DTV_CODE_RATE_LP);
    FACT("DTV_GUARD_INTERVAL", DTV_GUARD_INTERVAL);
    FACT("DTV_TRANSMISSION_MODE", DTV_TRANSMISSION_MODE);
    FACT("DTV_HIERARCHY", DTV_HIERARCHY);
    FACT("DTV_STREAM_ID", DTV_STREAM_ID);
    FACT("DTV_ENUM_DELSYS", DTV_ENUM_DELSYS);
    FACT("DTV_STAT_SIGNAL_STRENGTH", DTV_STAT_SIGNAL_STRENGTH);
    FACT("DTV_STAT_CNR", DTV_STAT_CNR);
    FACT("DTV_STAT_PRE_ERROR_BIT_COUNT", DTV_STAT_PRE_ERROR_BIT_COUNT);
    FACT("DTV_STAT_PRE_TOTAL_BIT_COUNT", DTV_STAT_PRE_TOTAL_BIT_COUNT);
    FACT("DTV_STAT_POST_ERROR_BIT_COUNT", DTV_STAT_POST_ERROR_BIT_COUNT);
    FACT("DTV_STAT_POST_TOTAL_BIT_COUNT", DTV_STAT_POST_TOTAL_BIT_COUNT);
    FACT("DTV_STAT_ERROR_BLOCK_COUNT", DTV_STAT_ERROR_BLOCK_COUNT);
    FACT("DTV_SCRAMBLING_SEQUENCE_INDEX", DTV_SCRAMBLING_SEQUENCE_INDEX);
    FACT("DTV_IOCTL_MAX_MSGS", DTV_IOCTL_MAX_MSGS);
    FACT("MAX_DTV_STATS", MAX_DTV_STATS);

    FACT("SYS_DVBC_ANNEX_A", SYS_DVBC_ANNEX_A);
    FACT("SYS_DVBC_ANNEX_B", SYS_DVBC_ANNEX_B);
    FACT("SYS_DVBC_ANNEX_C", SYS_DVBC_ANNEX_C);
    FACT("SYS_DVBT", SYS_DVBT);
    FACT("SYS_DVBT2", SYS_DVBT2);
    FACT("SYS_DVBS", SYS_DVBS);
    FACT("SYS_DVBS2", SYS_DVBS2);

    FACT("QPSK", QPSK);
    FACT("QAM_16", QAM_16);
    FACT("QAM_32", QAM_32);
    FACT("QAM_64", QAM_64);
    FACT("QAM_128", QAM_128);
    FACT("QAM_256", QAM_256);
    FACT("QAM_AUTO", QAM_AUTO);
    FACT("PSK_8", PSK_8);
    FACT("APSK_16", APSK_16);
    FACT("APSK_32", APSK_32);

    FACT("FEC_NONE", FEC_NONE);
    FACT("FEC_1_2", FEC_1_2);
    FACT("FEC_2_3", FEC_2_3);
    FACT("FEC_3_4", FEC_3_4);
    FACT("FEC_4_5", FEC_4_5);
    FACT("FEC_5_6", FEC_5_6);
    FACT("FEC_7_8", FEC_7_8);
    FACT("FEC_8_9", FEC_8_9);
    FACT("FEC_AUTO", FEC_AUTO);
    FACT("FEC_3_5", FEC_3_5);
    FACT("FEC_9_10", FEC_9_10);
    FACT("FEC_2_5", FEC_2_5);
    FACT("FEC_1_3", FEC_1_3);
    FACT("FEC_1_4", FEC_1_4);

    FACT("ROLLOFF_35", ROLLOFF_35);
    FACT("ROLLOFF_20", ROLLOFF_20);
    FACT("ROLLOFF_25", ROLLOFF_25);
    FACT("ROLLOFF_AUTO", ROLLOFF_AUTO);
    FACT("PILOT_ON", PILOT_ON);
    FACT("PILOT_OFF", PILOT_OFF);
    FACT("PILOT_AUTO", PILOT_AUTO);
    FACT("INVERSION_AUTO", INVERSION_AUTO);

    FACT("TRANSMISSION_MODE_2K", TRANSMISSION_MODE_2K);
    FACT("TRANSMISSION_MODE_8K", TRANSMISSION_MODE_8K);
    FACT("TRANSMISSION_MODE_AUTO", TRANSMISSION_MODE_AUTO);
    FACT("TRANSMISSION_MODE_4K", TRANSMISSION_MODE_4K);
    FACT("TRANSMISSION_MODE_1K", TRANSMISSION_MODE_1K);
    FACT("TRANSMISSION_MODE_16K", TRANSMISSION_MODE_16K);
    FACT("TRANSMISSION_MODE_32K", TRANSMISSION_MODE_32K);

    FACT("GUARD_INTERVAL_1_32", GUARD_INTERVAL_1_32);
    FACT("GUARD_INTERVAL_1_16", GUARD_INTERVAL_1_16);
    FACT("GUARD_INTERVAL_1_8", GUARD_INTERVAL_1_8);
    FACT("GUARD_INTERVAL_1_4", GUARD_INTERVAL_1_4);
    FACT("GUARD_INTERVAL_AUTO", GUARD_INTERVAL_AUTO);
    FACT("GUARD_INTERVAL_1_128", GUARD_INTERVAL_1_128);
    FACT("GUARD_INTERVAL_19_128", GUARD_INTERVAL_19_128);
    FACT("GUARD_INTERVAL_19_256", GUARD_INTERVAL_19_256);

    FACT("HIERARCHY_NONE", HIERARCHY_NONE);
    FACT("HIERARCHY_1", HIERARCHY_1);
    FACT("HIERARCHY_2", HIERARCHY_2);
    FACT("HIERARCHY_4", HIERARCHY_4);
    FACT("HIERARCHY_AUTO", HIERARCHY_AUTO);

    FACT("SEC_VOLTAGE_13", SEC_VOLTAGE_13);
    FACT("SEC_VOLTAGE_18", SEC_VOLTAGE_18);
    FACT("SEC_VOLTAGE_OFF", SEC_VOLTAGE_OFF);
    FACT("SEC_TONE_ON", SEC_TONE_ON);
    FACT("SEC_TONE_OFF", SEC_TONE_OFF);
    FACT("SEC_MINI_A", SEC_MINI_A);
    FACT("SEC_MINI_B", SEC_MINI_B);

    FACT("FE_HAS_SIGNAL", FE_HAS_SIGNAL);
    FACT("FE_HAS_CARRIER", FE_HAS_CARRIER);
    FACT("FE_HAS_VITERBI", FE_HAS_VITERBI);
    FACT("FE_HAS_SYNC", FE_HAS_SYNC);
    FACT("FE_HAS_LOCK", FE_HAS_LOCK);
    FACT("FE_TIMEDOUT", FE_TIMEDOUT);
    FACT("FE_SCALE_NOT_AVAILABLE", FE_SCALE_NOT_AVAILABLE);
    FACT("FE_SCALE_DECIBEL", FE_SCALE_DECIBEL);
    FACT("FE_SCALE_RELATIVE", FE_SCALE_RELATIVE);
    FACT("FE_SCALE_COUNTER", FE_SCALE_COUNTER);
    FACT("FE_QPSK", FE_QPSK);

    FACT("DMX_IN_FRONTEND", DMX_IN_FRONTEND);
    FACT("DMX_OUT_TS_TAP", DMX_OUT_TS_TAP);
    FACT("DMX_PES_OTHER", DMX_PES_OTHER);
    FACT("DMX_IMMEDIATE_START", DMX_IMMEDIATE_START);
    return 0;
}
