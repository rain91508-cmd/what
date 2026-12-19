// Digital clock: a hours:minutes:seconds counter.
//
// clk is the 1-second tick: every rising edge advances the time by
// one second. rst is asynchronous, active high, and clears the time
// to 00:00:00. en gates the counting (hold it high to run).
//
// The clock rolls over 23:59:59 -> 00:00:00.
module digital_clock (
    input  wire       clk,
    input  wire       rst,
    input  wire       en,
    output reg  [5:0] sec,
    output reg  [5:0] min,
    output reg  [4:0] hr
);
    always @(posedge clk or posedge rst) begin
        if (rst) begin
            sec <= 6'd0;
            min <= 6'd0;
            hr  <= 5'd0;
        end else if (en) begin
            if (sec == 6'd59) begin
                sec <= 6'd0;
                if (min == 6'd59) begin
                    min <= 6'd0;
                    if (hr == 5'd23)
                        hr <= 5'd0;
                    else
                        hr <= hr + 5'd1;
                end else begin
                    min <= min + 6'd1;
                end
            end else begin
                sec <= sec + 6'd1;
            end
        end
    end
endmodule
