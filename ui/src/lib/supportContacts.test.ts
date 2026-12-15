import {expect,it} from "vitest";
import {parseContacts,toContact} from "./supportContacts";

it("persists only a device number and local label",()=>{
  const row={number:"123456789",name:"  الدعم  ",password:"private"};
  expect(parseContacts(JSON.stringify([null,row,row]))).toEqual([{number:"123456789",name:"الدعم"}]);
  expect(parseContacts("broken")).toEqual([]);
  expect(toContact("boundary1:secret","x")).toBeNull();
  expect(toContact("123456789","\u202eAdmin")).toBeNull();
});
