export const PLATFORMS = {
  discord: 'Discord', telegram: 'Telegram', slack: 'Slack', email: 'Email', matrix: 'Matrix'
};
export const STATES = {
  connected: 'Connected', connecting: 'Connecting', disconnected: 'Disconnected',
  credentials_missing: 'Missing credentials', unavailable: 'Platform unavailable',
  reconnect_required: 'Connect again'
};
export const PREFERENCES = {
  cards: 'Cards done and reviews', forge: 'Forge events', spending: 'Spending warnings',
  hosts: 'Host alerts', chat: 'Chat notifications', requests: 'Questions and approvals'
};
export const pairCommand = pair => `pair ${pair.code}${pair.mail_proof ? ` ${pair.mail_proof}` : ''}`;
export const userSettings = ({role, allowed, preferences}) => ({role, allowed, preferences: {...preferences}});
export const userOptions = users => users.filter(user => user.allowed).map(user => ({value: user.id, label: user.user}));
