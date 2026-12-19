// SPDX-FileCopyrightText: 2026 Huang Rui <vowstar@gmail.com>
// SPDX-License-Identifier: MIT
module DitDahA1FloatFormat #(parameter W=32, FLEN=64, ZFA=0, ZFHMIN=0, ZFBFMIN=0)(
  input clock, reset, divideValid,
  input [31:0] instruction,
  input [63:0] a,b,c,
  input [2:0] roundingMode,
  output [63:0] result, divideResult,
  output [4:0] flags, divideFlags,
  output divideReady, divideDone,
  input arithmeticValid,
  output arithmeticDone,
  output [W-1:0] arithmeticResult,
  output [4:0] arithmeticFlags,
  input conversionValid,
  output conversionDone,
  output [63:0] conversionResult,
  output [4:0] conversionFlags
);
  localparam E=W==16?5:W==32?8:11, S=W-E;
  localparam [W-1:0] NAN=({W{1'b1}} >> 1) ^ ((1 << (S-2))-1);
  localparam [W-1:0] ONE=((1 << (E-1))-1) << (S-1);
  wire [W-1:0] av=W==16 ? ((FLEN==64 ? a[63:16]!=48'hffffffffffff : a[31:16]!=16'hffff) ? NAN : a[15:0]) :
                  W==32 && FLEN==64 && a[63:32]!=32'hffffffff ? NAN : a[W-1:0];
  wire [W-1:0] bv=W==16 ? ((FLEN==64 ? b[63:16]!=48'hffffffffffff : b[31:16]!=16'hffff) ? NAN : b[15:0]) :
                  W==32 && FLEN==64 && b[63:32]!=32'hffffffff ? NAN : b[W-1:0];
  wire [W-1:0] cv=W==16 ? ((FLEN==64 ? c[63:16]!=48'hffffffffffff : c[31:16]!=16'hffff) ? NAN : c[15:0]) :
                  W==32 && FLEN==64 && c[63:32]!=32'hffffffff ? NAN : c[W-1:0];
  wire [4:0] operation=instruction[31:27];
  wire fused=instruction[6:0]!=7'h53;
  wire add=operation<=1 && !fused, multiply=operation==2 && !fused;
  wire [W-1:0] mb=add?ONE:bv;
  wire [W-1:0] mc=add?bv:multiply?{av[W-1]^bv[W-1],{(W-1){1'b0}}}:cv;
  wire [W:0] ar,br,mbr,mcr,fma,quotient,integerFloat;
  wire [W-1:0] fmaRaw,divideRaw,divideDecoded,integerFloatRaw;
  wire [4:0] fmaFlags,integerFloatFlags,compareFlags;
  wire [1:0] fmaOperation=fused?instruction[3:2]:add?{1'b0,operation[0]}:2'b0;
  fNToRecFN #(E,S) encodeA(av,ar),encodeB(bv,br),encodeMb(mb,mbr),encodeMc(mc,mcr);
  DitDahA1FmaPipeline #(E,S) arithmetic(clock,reset,arithmeticValid,fmaOperation,ar,mbr,mcr,
    roundingMode,arithmeticDone,fma,fmaFlags);
  divSqrtRecFN_small #(E,S,0) division(~reset,clock,1'b1,divideReady,divideValid,operation==11,ar,br,roundingMode,divideDone,,quotient,divideFlags);
  recFNToFN #(E,S) decodeFma(fma,fmaRaw),decodeDivide(quotient,divideDecoded),decodeInteger(integerFloat,integerFloatRaw);
  // Recoded special values permit unspecified low exponent bits.
  assign divideRaw=quotient[W-1:W-3]==0?{quotient[W],{(W-1){1'b0}}}:
    quotient[W-1:W-3]==6?{quotient[W],{E{1'b1}},{(S-1){1'b0}}}:
    quotient[W-1:W-3]==7?NAN:divideDecoded;
  wire [63:0] integerInput=instruction[21]?a:instruction[20]?{32'b0,a[31:0]}:{{32{a[31]}},a[31:0]};
  wire intIsZero, intSign;
  wire signed [8:0] intSExp;
  wire [64:0] intSig;
  iNToRawFN #(64) fromIntegerRaw(!instruction[20],integerInput,intIsZero,intSign,intSExp,intSig);

  reg convValid;
  reg [4:0] convOp;
  reg [6:0] convInsn;
  reg [2:0] convRm;
  reg [W:0] convAr;
  reg [W-1:0] convAv;
  reg convIntZero, convIntSign;
  reg signed [8:0] convIntSExp;
  reg [64:0] convIntSig;
  always @(posedge clock) begin
    if(reset) convValid<=0;
    else begin
      convValid<=conversionValid;
      if(conversionValid) begin
        convOp<=operation;
        convInsn<=instruction[26:20];
        convRm<=roundingMode;
        convAr<=ar;
        convAv<=av;
        convIntZero<=intIsZero;
        convIntSign<=intSign;
        convIntSExp<=intSExp;
        convIntSig<=intSig;
      end
    end
  end

  wire roundInteger=ZFA && convOp==8 && convInsn[4:1]==2 && (W==16 ? convInsn[6:5]==2'b10 : !convInsn[6]);
  wire modularInteger=ZFA && W==64 && convOp==24 && convInsn[4:0]==8;
  wire [2:0] integerRounding=modularInteger?3'd1:convRm;
  roundAnyRawFNToRecFN #(7,64,E,S,5) roundIntegerResult(
    1'b1,1'b0,1'b0,1'b0,1'b0,convIntZero,convIntSign,convIntSExp,convIntSig,convRm,integerFloat,integerFloatFlags);
  wire [31:0] wordInteger;
  wire [63:0] longInteger;
  wire [2:0] wordFlags,longFlags;
  recFNToIN #(E,S,32) toWord(1'b1,convAr,integerRounding,!convInsn[0],wordInteger,wordFlags);
  recFNToIN #(E,S,64) toLong(1'b1,convAr,convRm,roundInteger||!convInsn[0],longInteger,longFlags);
  wire less,equal,greater,unordered;
  compareRecFN #(E,S) compare(ar,br,operation==20 && instruction[14:12]!=2 && !(ZFA && instruction[14]),less,equal,greater,unordered,compareFlags);
  wire [W-1:0] convertedRaw;
  wire [4:0] convFormatFlags;
  generate if(FLEN==64 && W!=16) begin
    localparam OW=W==32?64:32, OE=OW==32?8:11, OS=OW-OE;
    wire [OW-1:0] other=W==64 && a[63:32]!=32'hffffffff ? 32'h7fc00000 : a[OW-1:0];
    wire [OW:0] recoded;
    reg [OW:0] convRecoded;
    wire [W:0] converted;
    fNToRecFN #(OE,OS) encodeOther(other,recoded);
    always @(posedge clock) if(conversionValid) convRecoded<=recoded;
    recFNToRecFN #(OE,OS,E,S) convert(1'b1,convRecoded,convRm,converted,convFormatFlags);
    recFNToFN #(E,S) decodeConverted(converted,convertedRaw);
  end else begin
    assign convertedRaw=0;
    assign convFormatFlags=0;
  end endgenerate
  wire [W-1:0] roundedRaw,halfWidened;
  wire [15:0] halfNarrowed;
  wire [4:0] halfWidenFlags,halfNarrowFlags;
  wire [31:0] bfWidened;
  wire [15:0] bfNarrowed;
  wire [4:0] bfWidenFlags,bfNarrowFlags;
  generate if(ZFA) begin
    wire [W:0] roundedRecoded;
    iNToRecFN #(64,E,S) roundedInteger(1'b1,1'b1,longInteger,convRm,roundedRecoded,);
    recFNToFN #(E,S) decodeRounded(roundedRecoded,roundedRaw);
  end else assign roundedRaw=0;
  if(ZFHMIN && W!=16) begin
    wire [15:0] halfOperand=(FLEN==64 ? a[63:16]!=48'hffffffffffff : a[31:16]!=16'hffff)?16'h7e00:a[15:0];
    wire [16:0] halfRecoded,narrowRecoded;
    reg [16:0] convHalfRecoded;
    wire [W:0] wideRecoded;
    fNToRecFN #(5,11) encodeHalf(halfOperand,halfRecoded);
    always @(posedge clock) if(conversionValid) convHalfRecoded<=halfRecoded;
    recFNToRecFN #(5,11,E,S) widenHalf(1'b1,convHalfRecoded,convRm,wideRecoded,halfWidenFlags);
    recFNToFN #(E,S) decodeWidened(wideRecoded,halfWidened);
    recFNToRecFN #(E,S,5,11) narrowHalf(1'b1,convAr,convRm,narrowRecoded,halfNarrowFlags);
    recFNToFN #(5,11) decodeNarrowed(narrowRecoded,halfNarrowed);
  end else begin
    assign halfWidened=0; assign halfNarrowed=0; assign halfWidenFlags=0; assign halfNarrowFlags=0;
  end
  if(ZFBFMIN && W==32) begin
    wire [15:0] bfOperand=(FLEN==64 ? a[63:16]!=48'hffffffffffff : a[31:16]!=16'hffff)?16'h7fc0:a[15:0];
    reg [15:0] convBfOperand;
    always @(posedge clock) if(conversionValid) convBfOperand<=bfOperand;
    wire bfWidenNan=(&convBfOperand[14:7]) && (|convBfOperand[6:0]);
    assign bfWidened=bfWidenNan ? 32'h7fc00000 : {convBfOperand,16'h0000};
    assign bfWidenFlags={bfWidenNan && !convBfOperand[6],4'b0};
    wire bfSign=convAv[31];
    wire [7:0] bfExp=convAv[30:23];
    wire [22:0] bfFrac=convAv[22:0];
    wire bfExpOnes=&bfExp;
    wire bfExpZero=bfExp==8'b0;
    wire bfFracZero=bfFrac==23'b0;
    wire bfIsNan=bfExpOnes && !bfFracZero;
    wire bfIsInf=bfExpOnes && bfFracZero;
    wire bfIsZero=bfExpZero && bfFracZero;
    wire bfLsb=bfFrac[16];
    wire bfGuard=bfFrac[15];
    wire bfSticky=|bfFrac[14:0];
    wire bfInexact=bfGuard || bfSticky;
    wire bfInc=(convRm==3'd0 && bfGuard && (bfSticky || bfLsb)) ||
               (convRm==3'd2 && bfSign && bfInexact) ||
               (convRm==3'd3 && !bfSign && bfInexact) ||
               (convRm==3'd4 && bfGuard);
    wire [14:0] bfMagSum={bfExp,bfFrac[22:16]} + {14'b0,bfInc};
    wire bfOvf=&bfMagSum[14:7];
    wire bfNotTiny=(bfFrac[22:16]==7'h7f) && bfInc && bfGuard &&
                   (((convRm==3'd0 || convRm==3'd4) && bfFrac[14]) ||
                    (((convRm==3'd2 && bfSign) || (convRm==3'd3 && !bfSign)) && (|bfFrac[14:0])));
    wire bfUf=bfExpZero && !bfNotTiny && bfInexact;
    assign bfNarrowed=bfIsNan ? 16'h7fc0 : (bfIsInf || bfIsZero) ? {bfSign,bfExp,7'b0} : {bfSign,bfMagSum};
    assign bfNarrowFlags=bfIsNan ? {!bfFrac[22],4'b0} : (bfIsInf || bfIsZero) ? 5'b0 : bfOvf ? 5'b00101 : {3'b0,bfUf,bfInexact};
  end else begin
    assign bfWidened=0; assign bfNarrowed=0; assign bfWidenFlags=0; assign bfNarrowFlags=0;
  end endgenerate
  function automatic [W-1:0] immediateValue(input [4:0] index);
    integer exponent;
    reg [1:0] fraction;
    begin
      exponent=(1<<(E-1))-1; fraction=0;
      case(index)
        1: exponent=1;
        2: exponent=exponent-16; 3: exponent=exponent-15;
        4: exponent=exponent-8; 5: exponent=exponent-7;
        6: exponent=exponent-4; 7: exponent=exponent-3;
        8,9,10,11,12,13,14,15,16,17,18,19,20,21,22: begin exponent=exponent-2+(({27'b0,index}-8)>>2); fraction=index[1:0]; end
        23: exponent=exponent+2; 24: exponent=exponent+3; 25: exponent=exponent+4;
        26: exponent=exponent+7; 27: exponent=exponent+8;
        28: exponent=exponent+15; 29: exponent=exponent+16;
        30,31: begin exponent=(1<<E)-1; fraction=index==31?2:0; end
      endcase
      immediateValue=0;
      immediateValue[W-1]=index==0;
      immediateValue[W-2:S-1]=exponent[E-1:0];
      immediateValue[S-2 -: 2]=fraction;
    end
  endfunction
  function automatic [15:0] halfImmediateValue(input [4:0] index);
    case(index)
      5'd0:  halfImmediateValue = 16'hbc00;
      5'd1:  halfImmediateValue = 16'h0400;
      5'd2:  halfImmediateValue = 16'h0100;
      5'd3:  halfImmediateValue = 16'h0200;
      5'd4:  halfImmediateValue = 16'h1c00;
      5'd5:  halfImmediateValue = 16'h2000;
      5'd6:  halfImmediateValue = 16'h2c00;
      5'd7:  halfImmediateValue = 16'h3000;
      5'd8:  halfImmediateValue = 16'h3400;
      5'd9:  halfImmediateValue = 16'h3500;
      5'd10: halfImmediateValue = 16'h3600;
      5'd11: halfImmediateValue = 16'h3700;
      5'd12: halfImmediateValue = 16'h3800;
      5'd13: halfImmediateValue = 16'h3900;
      5'd14: halfImmediateValue = 16'h3a00;
      5'd15: halfImmediateValue = 16'h3b00;
      5'd16: halfImmediateValue = 16'h3c00;
      5'd17: halfImmediateValue = 16'h3d00;
      5'd18: halfImmediateValue = 16'h3e00;
      5'd19: halfImmediateValue = 16'h3f00;
      5'd20: halfImmediateValue = 16'h4000;
      5'd21: halfImmediateValue = 16'h4100;
      5'd22: halfImmediateValue = 16'h4200;
      5'd23: halfImmediateValue = 16'h4400;
      5'd24: halfImmediateValue = 16'h4800;
      5'd25: halfImmediateValue = 16'h4c00;
      5'd26: halfImmediateValue = 16'h5800;
      5'd27: halfImmediateValue = 16'h5c00;
      5'd28: halfImmediateValue = 16'h7800;
      5'd29: halfImmediateValue = 16'h7c00;
      5'd30: halfImmediateValue = 16'h7c00;
      5'd31: halfImmediateValue = 16'h7e00;
    endcase
  endfunction
  localparam BIAS=(1<<(E-1))-1;
  wire convNanA=&convAv[W-2:S-1] && |convAv[S-2:0];
  wire convExpOnes=&convAv[W-2:S-1];
  wire integralMagnitude=convAv[W-2:S-1]>=BIAS+S-1;
  wire signed [E:0] exponent=$signed({1'b0,convAv[W-2:S-1]})-BIAS;
  wire [63:0] significand={{(64-S){1'b0}},1'b1,convAv[S-2:0]};
  wire [63:0] modularMagnitude=exponent<0 || exponent>=S-1+32 ? 0 :
    exponent>=S-1 ? significand<<(exponent-(S-1)) : significand>>((S-1)-exponent);
  wire [31:0] modularWord=convAv[W-1]?-modularMagnitude[31:0]:modularMagnitude[31:0];
  wire nanA=&av[W-2:S-1] && |av[S-2:0], nanB=&bv[W-2:S-1] && |bv[S-2:0];
  wire zeroA=av[W-2:0]==0, zeroB=bv[W-2:0]==0;
  wire [W-1:0] minimum=nanA?(nanB?NAN:bv):nanB?av:zeroA&&zeroB?{av[W-1]|bv[W-1],{(W-1){1'b0}}}:less?av:bv;
  wire [W-1:0] maximum=nanA?(nanB?NAN:bv):nanB?av:zeroA&&zeroB?{av[W-1]&bv[W-1],{(W-1){1'b0}}}:greater?av:bv;
  wire [W-1:0] injected={instruction[13]?av[W-1]^bv[W-1]:instruction[12]?~bv[W-1]:bv[W-1],av[W-2:0]};
  wire expZero=av[W-2:S-1]==0, expOnes=&av[W-2:S-1], fractionZero=av[S-2:0]==0;
  wire [9:0] classification={expOnes&&!fractionZero&&av[S-2],expOnes&&!fractionZero&&!av[S-2],
    !av[W-1]&&expOnes&&fractionZero,!av[W-1]&&!expZero&&!expOnes,!av[W-1]&&expZero&&!fractionZero,!av[W-1]&&zeroA,
    av[W-1]&&zeroA,av[W-1]&&expZero&&!fractionZero,av[W-1]&&!expZero&&!expOnes,av[W-1]&&expOnes&&fractionZero};
  wire [63:0] bfWidenedExt = {32'b0, bfWidened};
  function automatic [W-1:0] boxHalf(input [15:0] v);
    reg [63:0] full;
    begin
      full = {48'hffffffffffff, v};
      boxHalf = full[W-1:0];
    end
  endfunction
  function automatic [63:0] boxResult(input [W-1:0] v);
    reg [63:0] full;
    begin
      full = {64{1'b0}};
      full[W-1:0] = v;
      if(W==16) boxResult=FLEN==64?{48'hffffffffffff,full[15:0]}:{32'b0,16'hffff,full[15:0]};
      else if(W==32) boxResult=FLEN==64?{32'hffffffff,full[31:0]}:{32'b0,full[31:0]};
      else boxResult=full;
    end
  endfunction
  reg [W-1:0] floating;
  reg [63:0] selected;
  reg [4:0] exceptions;
  always @* begin
    floating=0; selected=0; exceptions=0;
    if(!fused) case(operation)
      4: begin floating=injected; exceptions=0; end
      5: begin floating=ZFA && instruction[13] && (nanA||nanB)?NAN:instruction[12]?maximum:minimum; exceptions=compareFlags; end
      20: begin selected=instruction[14:12]==2?equal:instruction[12]?less:less||equal; exceptions=compareFlags; end
      28: begin selected=instruction[12]?{54'b0,classification}:(ZFHMIN||ZFBFMIN)&&instruction[26:25]==2?{{48{a[15]}},a[15:0]}:W==32?{{32{a[31]}},a[31:0]}:a; exceptions=0; end
      30: begin floating=ZFA&&instruction[24:20]==1?(ZFHMIN&&instruction[26:25]==2?boxHalf(halfImmediateValue(instruction[19:15])):W==16?boxHalf(halfImmediateValue(instruction[19:15])):immediateValue(instruction[19:15])):(ZFHMIN||ZFBFMIN)&&instruction[26:25]==2?boxHalf(a[15:0]):a[W-1:0]; exceptions=0; end
      default: begin end
    endcase
    if(fused || !(operation==20 || operation==28))
      selected=boxResult(floating);
  end
  reg [W-1:0] convFloating;
  reg [63:0] convSelected;
  reg [4:0] convExceptions;
  wire [2:0] integerFlags=convInsn[1]?longFlags:wordFlags;
  always @* begin
    convFloating=0; convSelected=0; convExceptions=0;
    case(convOp)
      8: begin
        convFloating=convertedRaw; convExceptions=convFormatFlags;
        if(ZFBFMIN && W==32 && convInsn==7'b10_01000) begin convFloating=boxHalf(bfNarrowed); convExceptions=bfNarrowFlags; end
        else if(ZFBFMIN && W==32 && convInsn==7'b00_00110) begin convFloating=bfWidenedExt[W-1:0]; convExceptions=bfWidenFlags; end
        else if(ZFHMIN && W!=16 && convInsn[6:5]==2) begin convFloating=boxHalf(halfNarrowed); convExceptions=halfNarrowFlags; end
        else if(ZFHMIN && W!=16 && convInsn[4:0]==2) begin convFloating=halfWidened; convExceptions=halfWidenFlags; end
        else if(roundInteger) begin
          convFloating=convNanA?NAN:integralMagnitude?convAv:roundedRaw[W-2:0]==0?{convAv[W-1],{(W-1){1'b0}}}:roundedRaw;
          convExceptions={convNanA&&!convAv[S-2],3'b0,convInsn[0]&&!integralMagnitude&&longFlags[0]};
        end
      end
      24: begin
        convSelected=convInsn[1]?longInteger:{{32{wordInteger[31]}},wordInteger};
        if(modularInteger) convSelected=convExpOnes?0:{{32{modularWord[31]}},modularWord};
        convExceptions={|integerFlags[2:1],3'b0,integerFlags[0]&&!(|integerFlags[2:1])};
      end
      26: begin convFloating=integerFloatRaw; convExceptions=integerFloatFlags; end
      default: begin end
    endcase
    if(convOp!=24)
      convSelected=boxResult(convFloating);
  end
  assign result=selected;
  assign flags=exceptions;
  assign divideResult=boxResult(divideRaw);
  assign arithmeticResult=fmaRaw;
  assign arithmeticFlags=fmaFlags;
  assign conversionDone=convValid;
  assign conversionResult=convSelected;
  assign conversionFlags=convExceptions;
endmodule

module DitDahA1FmaPipeline #(parameter E=11, S=53)(
  input clock, reset, inValid,
  input [1:0] operation,
  input [E+S:0] a, b, c,
  input [2:0] roundingMode,
  output outValid,
  output [E+S:0] result,
  output [4:0] flags
);
  localparam DISTANCE=$clog2(S+1), METADATA=6+(E+2)+DISTANCE+(S+2)+3;
  wire [S-1:0] left, right;
  wire [2*S-1:0] lowAddend;
  wire [5:0] state;
  wire signed [E+1:0] exponent;
  wire [DISTANCE-1:0] distance;
  wire [S+1:0] highAddend;
  mulAddRecFNToRaw_preMul #(E,S) align(1'b1,operation,a,b,c,roundingMode,
    left,right,lowAddend,state,exponent,distance,highAddend);

  reg alignedValid;
  reg [S-1:0] heldLeft, heldRight;
  reg [2*S-1:0] heldAddend;
  reg [METADATA-1:0] alignedMetadata;
  wire [2*S:0] multiplySum=heldLeft*heldRight+heldAddend;
  wire [2*S:0] sum;
  wire [METADATA-1:0] summedMetadata;
  always @(posedge clock) begin
    if(reset) alignedValid<=0;
    else begin
      alignedValid<=inValid;
      if(inValid) begin
        {heldLeft,heldRight,heldAddend}<={left,right,lowAddend};
        alignedMetadata<={state,exponent,distance,highAddend,roundingMode};
      end
    end
  end

  wire outValid_preRound;
  reg summedValid;
  reg [2*S:0] heldSum;
  reg [METADATA-1:0] heldMetadata;
  always @(posedge clock) begin
    if(reset) summedValid<=0;
    else begin
      summedValid<=alignedValid;
      if(alignedValid) begin
        heldSum<=multiplySum;
        heldMetadata<=alignedMetadata;
      end
    end
  end
  assign {outValid_preRound,sum,summedMetadata}={summedValid,heldSum,heldMetadata};

  wire [5:0] summedState;
  wire signed [E+1:0] summedExponent, rawExponent;
  wire [DISTANCE-1:0] summedDistance;
  wire [S+1:0] summedHighAddend;
  wire [2:0] summedRounding;
  wire invalid, nan, infinity, zero, sign;
  wire [S+2:0] significand;
  assign {summedState,summedExponent,summedDistance,summedHighAddend,summedRounding}=summedMetadata;
  mulAddRecFNToRaw_postMul #(E,S) normalize(summedState,summedExponent,summedDistance,
    summedHighAddend,sum,summedRounding,invalid,nan,infinity,zero,sign,rawExponent,significand);
  reg normValid, normInvalid, normNan, normInf, normZero, normSign;
  reg signed [E+1:0] normExponent;
  reg [S+2:0] normSignificand;
  reg [2:0] normRounding;
  always @(posedge clock) begin
    if (reset) normValid <= 0;
    else begin
      normValid <= outValid_preRound;
      if (outValid_preRound) begin
        normInvalid <= invalid;
        normNan <= nan;
        normInf <= infinity;
        normZero <= zero;
        normSign <= sign;
        normExponent <= rawExponent;
        normSignificand <= significand;
        normRounding <= summedRounding;
      end
    end
  end
  assign outValid = normValid;
  roundRawFNToRecFN #(E,S,0) roundResult(1'b1,normInvalid,1'b0,normNan,normInf,normZero,normSign,
    normExponent,normSignificand,normRounding,result,flags);
endmodule

module DitDahA1Fpu #(parameter FLEN=64, ZFA=0, ZFHMIN=0, ZFH=0, ZFBFMIN=0)(
  input clock, reset, input_valid,
  output input_ready,
  input [31:0] input_bits_instruction,
  input [63:0] input_bits_a,input_bits_b,input_bits_c,
  input [2:0] input_bits_roundingMode,
  output output_valid,
  input output_ready,
  output [63:0] output_bits_value,
  output [4:0] output_bits_flags
);
  localparam HAS_ZFHMIN = (ZFHMIN != 0 || ZFH != 0) ? 1 : 0;
  reg busy,valid;
  reg arithmeticPending,conversionPending;
  reg [63:0] value;
  reg [4:0] flags;
  wire isHalfFmt=input_bits_instruction[26:25]==2'd2;
  wire isHalfCrossCvt=isHalfFmt && input_bits_instruction[6:0]==7'h53 &&
    input_bits_instruction[31:27]==5'd8 &&
    (input_bits_instruction[24:20]==5'd0 || input_bits_instruction[24:20]==5'd1 || input_bits_instruction[24:20]==5'd8);
  wire isHalfMoveOrFli=isHalfFmt && input_bits_instruction[6:0]==7'h53 &&
    ((input_bits_instruction[31:27]==5'd28 && input_bits_instruction[14:12]==3'd0) ||
     (input_bits_instruction[31:27]==5'd30));
  wire halfPrecision=(ZFH!=0) && isHalfFmt && !isHalfCrossCvt && !isHalfMoveOrFli;
  wire doublePrecision=input_bits_instruction[26:25]==2'd1 ||
    (HAS_ZFHMIN && isHalfFmt && input_bits_instruction[6:0]==7'h53 &&
     input_bits_instruction[31:27]==5'd8 && input_bits_instruction[24:20]==5'd1);
  wire division=input_bits_instruction[6:0]==7'h53 && (input_bits_instruction[31:27]==3 || input_bits_instruction[31:27]==11);
  wire multiplyAdd=input_bits_instruction[6:0]!=7'h53 || input_bits_instruction[31:27]<=2;
  wire conversion=input_bits_instruction[6:0]==7'h53 && (input_bits_instruction[31:27]==8 || input_bits_instruction[31:27]==24 || input_bits_instruction[31:27]==26);
  wire singleArithmetic=multiplyAdd && !doublePrecision && !halfPrecision;
  wire doubleArithmetic=FLEN==64 && multiplyAdd && doublePrecision;
  wire halfArithmetic=(ZFH!=0) && multiplyAdd && halfPrecision;
  wire arithmetic=singleArithmetic || doubleArithmetic || halfArithmetic;
  wire singleConversion=conversion && !doublePrecision && !halfPrecision;
  wire doubleConversion=FLEN==64 && conversion && doublePrecision;
  wire halfConversion=(ZFH!=0) && conversion && halfPrecision;
  wire singleArithmeticDone,doubleArithmeticDone,halfArithmeticDone;
  wire [31:0] singleArithmeticResult;
  wire [63:0] doubleArithmeticResult;
  wire [15:0] halfArithmeticResult;
  wire [4:0] singleArithmeticFlags,doubleArithmeticFlags,halfArithmeticFlags;
  wire singleConversionDone,doubleConversionDone,halfConversionDone;
  wire [63:0] singleConversionResult,doubleConversionResult,halfConversionResult;
  wire [4:0] singleConversionFlags,doubleConversionFlags,halfConversionFlags;
  wire [63:0] singleResult,doubleResult,halfResult,singleDivide,doubleDivide,halfDivide;
  wire [4:0] singleFlags,doubleFlags,halfFlags,singleDivideFlags,doubleDivideFlags,halfDivideFlags;
  wire singleReady,doubleReady,halfReady,singleDone,doubleDone,halfDone;
  wire accept=input_valid&&input_ready;
  DitDahA1FloatFormat #(32,FLEN,ZFA,HAS_ZFHMIN,ZFBFMIN) singleUnit(clock,reset,accept&&division&&!doublePrecision&&!halfPrecision,input_bits_instruction,input_bits_a,input_bits_b,input_bits_c,input_bits_roundingMode,
    singleResult,singleDivide,singleFlags,singleDivideFlags,singleReady,singleDone,
    accept&&singleArithmetic,singleArithmeticDone,singleArithmeticResult,singleArithmeticFlags,
    accept&&singleConversion,singleConversionDone,singleConversionResult,singleConversionFlags);
  generate if(FLEN==64) begin
    DitDahA1FloatFormat #(64,FLEN,ZFA,HAS_ZFHMIN,0) doubleUnit(clock,reset,accept&&division&&doublePrecision,input_bits_instruction,input_bits_a,input_bits_b,input_bits_c,input_bits_roundingMode,
      doubleResult,doubleDivide,doubleFlags,doubleDivideFlags,doubleReady,doubleDone,
      accept&&doubleArithmetic,doubleArithmeticDone,doubleArithmeticResult,doubleArithmeticFlags,
      accept&&doubleConversion,doubleConversionDone,doubleConversionResult,doubleConversionFlags);
  end else begin
    assign doubleResult=0; assign doubleDivide=0; assign doubleFlags=0; assign doubleDivideFlags=0; assign doubleReady=0; assign doubleDone=0;
    assign doubleArithmeticDone=0;
    assign doubleArithmeticResult=0;
    assign doubleArithmeticFlags=0;
    assign doubleConversionDone=0;
    assign doubleConversionResult=0;
    assign doubleConversionFlags=0;
  end
  if(ZFH!=0) begin
    DitDahA1FloatFormat #(16,FLEN,ZFA,0,0) halfUnit(clock,reset,accept&&division&&halfPrecision,input_bits_instruction,input_bits_a,input_bits_b,input_bits_c,input_bits_roundingMode,
      halfResult,halfDivide,halfFlags,halfDivideFlags,halfReady,halfDone,
      accept&&halfArithmetic,halfArithmeticDone,halfArithmeticResult,halfArithmeticFlags,
      accept&&halfConversion,halfConversionDone,halfConversionResult,halfConversionFlags);
  end else begin
    assign halfResult=0; assign halfDivide=0; assign halfFlags=0; assign halfDivideFlags=0; assign halfReady=0; assign halfDone=0;
    assign halfArithmeticDone=0;
    assign halfArithmeticResult=0;
    assign halfArithmeticFlags=0;
    assign halfConversionDone=0;
    assign halfConversionResult=0;
    assign halfConversionFlags=0;
  end endgenerate
  assign input_ready=!busy&&!valid&&(!division||(doublePrecision?doubleReady:halfPrecision?halfReady:singleReady));
  assign output_valid=valid;
  assign output_bits_value=value;
  assign output_bits_flags=flags;
  always @(posedge clock) begin
    if(reset) begin busy<=0;valid<=0;arithmeticPending<=0;conversionPending<=0;end
    else begin
      if(valid&&output_ready)valid<=0;
      if(accept) begin
        if(division||arithmetic||conversion) begin busy<=1;arithmeticPending<=arithmetic;conversionPending<=conversion;end
        else begin valid<=1;value<=doublePrecision?doubleResult:halfPrecision?halfResult:singleResult;flags<=doublePrecision?doubleFlags:halfPrecision?halfFlags:singleFlags;end
      end
      if(busy&&arithmeticPending&&(singleArithmeticDone||doubleArithmeticDone||halfArithmeticDone)) begin
        busy<=0;valid<=1;arithmeticPending<=0;
        value<=doubleArithmeticDone?doubleArithmeticResult:
               halfArithmeticDone?(FLEN==64?{48'hffffffffffff,halfArithmeticResult}:{32'h0,16'hffff,halfArithmeticResult}):
               {FLEN==64?32'hffffffff:32'h0,singleArithmeticResult};
        flags<=doubleArithmeticDone?doubleArithmeticFlags:halfArithmeticDone?halfArithmeticFlags:singleArithmeticFlags;
      end
      if(busy&&conversionPending&&(singleConversionDone||doubleConversionDone||halfConversionDone)) begin
        busy<=0;valid<=1;conversionPending<=0;
        value<=doubleConversionDone?doubleConversionResult:halfConversionDone?halfConversionResult:singleConversionResult;
        flags<=doubleConversionDone?doubleConversionFlags:halfConversionDone?halfConversionFlags:singleConversionFlags;
      end
      if(busy&&!arithmeticPending&&!conversionPending&&(singleDone||doubleDone||halfDone)) begin
        busy<=0;valid<=1;
        value<=doubleDone?doubleDivide:halfDone?halfDivide:singleDivide;
        flags<=doubleDone?doubleDivideFlags:halfDone?halfDivideFlags:singleDivideFlags;
      end
    end
  end
endmodule
