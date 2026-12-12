const active = new Set(['requested', 'pushing', 'pr_open', 'waiting_on_checks', 'draft_open', 'waiting_for_review', 'merging']);

export const publicationOwnsCard = row => active.has(row?.state) || row?.state === 'closed';
export const canAbandonPublication = row => publicationOwnsCard(row) || row?.state === 'failed';
export const mergingPublication = row => row?.number && ['pr_open', 'waiting_on_checks', 'waiting_for_review', 'merging'].includes(row.state) && row.policy !== 'draft_pr';

export function publicationLabel(row) {
  if (!row) return 'No publication state was reported.';
  const pr = row.forge === 'GitLab' ? 'MR' : 'PR';
  switch (row.state) {
    case 'requested': return 'Publication requested';
    case 'pushing': return 'Pushing verified candidate';
    case 'pr_open': return `${pr} #${row.number} open`;
    case 'waiting_on_checks': return 'Waiting on checks';
    case 'draft_open': return `${pr} open (draft)`;
    case 'waiting_for_review': return 'Waiting for review';
    case 'merging': return 'Merging';
    case 'merged': return 'Merged';
    case 'secondary_published':
      if (row.secondary_publication?.action === 'branch') return 'Branch published to secondary';
      if (row.secondary_publication?.action === 'draft_pr') return `Draft ${pr} opened on secondary`;
      return 'Published to secondary';
    case 'failed': return 'Publication failed';
    case 'closed': return `${pr} closed`;
    case 'abandoned': return 'Publication abandoned';
    default: return 'Publication state unavailable.';
  }
}
