import { describe, expect, it } from 'vitest';
import html from '../studio.html?raw';

describe('studio.html', () => {
  it('has no <form>, so Enter in the name field cannot reload the page and drop edit mode', () => {
    expect(html).not.toMatch(/<form\b/i);
  });
});
