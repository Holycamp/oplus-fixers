package vendor.oplus.hardware.charger;

interface ICharger {
    // String-valued getters
    String getPsyBatteryStatus();
    String getUisohDebugParameterInfo();
    String healthd_update_ui_soc_decimal();
    String queryChargeInfo();
    String getChgConfig();
    String getPsyBatterySN();
    String getUsbCurrentEyeDiagram();

    // int32 getters
    int getBattAuthenticate();
    int getBattPPSChgIng();
    int getBattPPSChgPower();
    int getBattShortIcOtpStatus();
    int getBattVoocChgIng();
    int getBatteryVoltageNow();
    int getFastCharge();
    int getPsyAcOnline();
    int getPsyBatteryCC();
    int getPsyBatteryCurrentNow();
    int getPsyBatteryFcc();
    int getPsyBatteryHmac();
    int getPsyBatteryLevel();
    int getPsyBatteryNotify();
    int getPsyBatteryRm();
    int getPsyBatteryShortFeature();
    int getPsyBatteryShortStatus();
    int getPsyBatteryTemp();
    int getPsyChargeTech();
    int getPsyFastChgType();
    int getPsyInputCurrent();
    int getPsyPcPortOnline();
    int getPsyUsbOnline();
    int getUIsohValue();
    int getUsbInputCurrentNow();
    int getWiredOtgOnline();
    int getPsyOtgSwitch();

    // setters / commands
    void notifyScreenStatus(int status);
    void setPsyMmiChgEn(String val);
    void setPsyOtgSwitch(String val);
    int setChgConfig(int cmd, String arg1, int arg2);
    void setUsbEyeDiagram(int cmd, String arg1, boolean arg2);
}
