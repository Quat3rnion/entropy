export const PLATFORMS = {
  discord: 'Discord', telegram: 'Telegram', slack: 'Slack', email: 'Email', matrix: 'Matrix'
};
const credentialLabels = {
  discord: {token: 'bot token'}, telegram: {token: 'bot token'}, matrix: {token: 'access token'},
  slack: {token: 'bot token', app_token: 'app token'}, email: {imap_password: 'IMAP password', smtp_password: 'SMTP password'}
};
const hostLabels = {matrix: {homeserver: 'Homeserver'}, email: {address: 'Email address', imap_host: 'IMAP host', smtp_host: 'SMTP host'}};
function label(labels, platform, name) {
  return Object.hasOwn(labels, platform) && Object.hasOwn(labels[platform], name) ? labels[platform][name] : '';
}
export const credentialLabel = (platform, name) => label(credentialLabels, platform, name);
export const hostLabel = (platform, name) => label(hostLabels, platform, name);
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
/** The settings of a paired user as one flat form. The controller stores an absent preference as off. */
export const userForm = ({role, allowed, preferences}) => ({role, allowed, ...Object.fromEntries(Object.keys(PREFERENCES).map(key => [key, preferences?.[key] === true]))});
export const userOptions = users => users.filter(user => user.allowed).map(user => ({value: user.id, label: user.user}));
