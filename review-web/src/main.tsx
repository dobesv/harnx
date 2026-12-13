// SPDX-License-Identifier: MIT OR Apache-2.0

import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles/review.css';
import App from './App.tsx';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
