// node --test tests/
import test from 'node:test';
import assert from 'node:assert/strict';
import '../extension/sites.js';

test('a site turned off covers www, subdomains and any port, nothing else', () => {
  const off = [siteOf('https://www.example.com/page')];
  assert.deepEqual(off, ['example.com']);
  for (const u of ['https://example.com/', 'http://www.example.com/a', 'https://cdn.example.com/x', 'http://example.com:8080/']) assert.ok(isOff(off, u), u);
  for (const u of ['https://badexample.com/', 'https://example.com.evil.net/', 'https://other.com/?u=example.com', 'chrome://extensions', '', undefined]) assert.ok(!isOff(off, u), String(u));
});

test('nothing is off by default, and browser pages have no site', () => {
  assert.equal(isOff(undefined, 'https://example.com/'), false);
  assert.equal(siteOf('chrome://extensions'), '');
  assert.equal(siteOf('file:///C:/a.html'), '');
});
