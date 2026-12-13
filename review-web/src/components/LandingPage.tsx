// SPDX-License-Identifier: MIT OR Apache-2.0

import { useState, type FormEvent } from 'react';
import type { Source } from '../types.ts';
import { buildCompareUrl } from '../lib/routes.ts';

interface LandingPageProps {
  publicBase: string;
  onNavigate: (path: string) => void;
}

export function LandingPage({ publicBase, onNavigate }: LandingPageProps) {
  const [ownerRepo, setOwnerRepo] = useState('');
  const [base, setBase] = useState('');
  const [head, setHead] = useState('');
  const [source, setSource] = useState<Source>('github');
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = ownerRepo.trim();
    const parts = trimmed.split('/');
    if (parts.length !== 2 || !parts[0] || !parts[1]) {
      setError('Enter repository as owner/repo.');
      return;
    }
    const cleanHead = head.trim();
    if (!cleanHead) {
      setError('Enter a head branch, commit SHA, or WORKTREE.');
      return;
    }
    if (cleanHead === 'WORKTREE' && source !== 'local') {
      setError('WORKTREE requires local source mode.');
      return;
    }
    setError(null);
    const nextUrl = buildCompareUrl(publicBase, {
      owner: parts[0],
      repo: parts[1],
      base: base.trim() || undefined,
      head: cleanHead,
      source,
    });
    onNavigate(nextUrl);
  };

  return (
    <main className="rv-center-stage">
      <section className="rv-card rv-landing-card" aria-labelledby="rv-landing-heading">
        <h1 id="rv-landing-heading" className="rv-card-title">
          Open a GitHub diff review
        </h1>
        <p className="rv-card-subtitle">
          Paste a GitHub comparison path directly into the browser URL, or open a repository
          comparison below.
        </p>

        <form className="rv-form" onSubmit={handleSubmit}>
          <label className="rv-field">
            <span className="rv-field-label">Repository (owner/repo)</span>
            <input
              type="text"
              className="rv-input"
              placeholder="owner/repo"
              value={ownerRepo}
              onChange={(event) => setOwnerRepo(event.target.value)}
              required
            />
          </label>

          <div className="rv-field-row">
            <label className="rv-field">
              <span className="rv-field-label">Base ref (optional — defaults to remote HEAD)</span>
              <input
                type="text"
                className="rv-input"
                placeholder="main"
                value={base}
                onChange={(event) => setBase(event.target.value)}
              />
            </label>

            <label className="rv-field">
              <span className="rv-field-label">Head ref / SHA</span>
              <input
                type="text"
                className="rv-input"
                placeholder="feature/name"
                value={head}
                onChange={(event) => setHead(event.target.value)}
                required
              />
            </label>
          </div>

          <fieldset className="rv-fieldset">
            <legend className="rv-field-label">Source</legend>
            <div className="rv-radio-row">
              <label className="rv-radio-label">
                <input
                  type="radio"
                  name="source"
                  value="github"
                  checked={source === 'github'}
                  onChange={() => setSource('github')}
                />
                <span>GitHub pushed refs</span>
              </label>
              <label className="rv-radio-label">
                <input
                  type="radio"
                  name="source"
                  value="local"
                  checked={source === 'local'}
                  onChange={() => setSource('local')}
                />
                <span>Configured local checkout / WORKTREE</span>
              </label>
            </div>
          </fieldset>

          {error && (
            <p className="rv-inline-error" role="alert">
              {error}
            </p>
          )}

          <div className="rv-form-actions">
            <button type="submit" className="rv-btn rv-btn-primary">
              Open comparison
            </button>
          </div>
        </form>
      </section>
    </main>
  );
}
