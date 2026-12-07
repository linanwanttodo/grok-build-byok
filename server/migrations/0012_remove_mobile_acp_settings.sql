DELETE FROM service_settings
WHERE setting_key IN (
    'mobile_pairing_token',
    'mobile_sessions',
    'acp_agent_command',
    'acp_custom_agents'
);
